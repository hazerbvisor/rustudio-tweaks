//! Engine API domain: anim (Humanoid state API, Animator, AnimationTrack,
//! animation clips, curves, keyframes, IKControl, Motor / Motor6D /
//! JointInstance). See crates/rustudio-engine/src/domains/mod.rs for the hook contract and
//! checks/parity/anim.md for the Studio measurements behind each member.
//!
//! - anim_lib.luau: curves (FloatCurve / RotationCurve / ValueCurve /
//!   MarkerCurve / EulerRotationCurve / Vector3Curve / CompositeValueCurve),
//!   Keyframe / Pose / KeyframeSequence, the clip providers, the Animator /
//!   AnimationTrack extras, AnimationNodeDefinition, AnimationRigData and the
//!   Humanoid members written in Luau (statuses, GetAppliedDescription,
//!   ReplaceBodyPartR15, BuildRigFromAttachments, GetRelativeVelocityAtFloor).
//! - anim_ik.rs: IKControl solving and its getters.
//! - anim_types.rs: RotationCurveKey / ValueCurveKey.
//! - here: dispatch, Humanoid Set/GetStateEnabled (+ StateEnabledChanged),
//!   Motor stepping, JointInstance.Active, the Animator's read-only values.
//!
//! What Studio can't do here either (behaviour copied from Studio 0.746):
//! the Humanoid status calls answer false and fire nothing;
//! CompositeValueCurve is flag-disabled (empty); ValueCurve is inert for
//! scripts; GetClipEvaluatorAsync / RegisterEvaluationParallelCallback /
//! AnimationTrack target calls raise Studio's "not enabled / not available"
//! errors; RTAnimationTracker's TrackerError / TrackerPrompt never fire
//! (no camera / face tracker); Motor6D.ChildName / ParentName are
//! NotScriptable ("not a valid member", as Studio says).
#![allow(unused_imports, unused_variables)]

use std::collections::HashMap;

use glam::{Mat3, Vec3};
use mlua::{Function, Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};

use crate::runtime::*;

thread_local! {
    /// Animation assets decoding on the asset workers (`__rs_anim_asset`),
    /// by asset id; None: the bytes didn't decode.
    static DECODES: std::cell::RefCell<rustudio_core::asset_work::Jobs<Option<rbx_dom_weak::WeakDom>>> =
        std::cell::RefCell::new(Default::default());
    /// Non-KeyframeSequence clips (CurveAnimation) already decoded on a worker
    /// by `anim_tracks`, handed straight to `__rs_anim_asset` without a second decode.
    static STASHED_DOMS: std::cell::RefCell<HashMap<u64, rbx_dom_weak::WeakDom>> =
        std::cell::RefCell::new(HashMap::new());
}

pub(super) fn stash_decoded_dom(id: u64, dom: rbx_dom_weak::WeakDom) {
    STASHED_DOMS.with(|m| m.borrow_mut().insert(id, dom));
}

#[path = "anim_ik.rs"]
mod anim_ik;
#[path = "anim_types.rs"]
pub mod anim_types;
#[path = "anim_tween.rs"]
pub mod anim_tween;
#[path = "anim_tracks.rs"]
pub mod anim_tracks;
#[path = "anim_retarget.rs"]
pub mod anim_retarget;

/// Native steps queued among the frame's RunService events
/// (`Runtime::fire`), run at their place in the signal queue: Studio steps
/// TweenService after the client's PreRender handlers (the server's
/// Heartbeat ones) and the Animator after the PreAnimation handlers.
pub const HOOK_TWEEN: &str = "\0tween";
pub const HOOK_ANIMATE: &str = "\0animate";

/// The frame hook that follows a RunService event on this side, if any.
pub fn hook_after(side: Side, event: &str) -> Option<&'static str> {
    match event {
        "PreAnimation" => Some(HOOK_ANIMATE),
        "PreRender" if side == Side::Client => Some(HOOK_TWEEN),
        "Heartbeat" if side != Side::Client => Some(HOOK_TWEEN),
        _ => None,
    }
}

/// Runs a queued frame hook (from the signal flush / dispatch).
pub fn run_hook(lua: &Lua, name: &str, args: &[Value]) {
    let dt = match args.first() {
        Some(Value::Number(n)) => *n,
        _ => 0.0,
    };
    let r = match name {
        HOOK_TWEEN => {
            let _s = rustudio_core::bench::scope("tween_step");
            anim_tween::step(lua, dt)
        }
        HOOK_ANIMATE => {
            let _s = rustudio_core::bench::scope("animate_step");
            animate(lua, dt)
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        if let Ok(mut w) = world(lua) {
            w.output.push((rustudio_core::log::Level::Error, format!("{name}: {e}")));
        }
    }
}

/// The Animator's step: humanoids, tracks (anim_tracks.rs), then IKControls.
fn animate(lua: &Lua, dt: f64) -> mlua::Result<()> {
    step_humanoids(lua, dt)?;
    anim_tracks::step(lua, dt)?;
    after(lua, dt as f32)
}

pub const METHODS: &[(&str, &str)] = &[
    // Humanoid
    ("AddStatus", "Humanoid"),
    ("RemoveStatus", "Humanoid"),
    ("HasStatus", "Humanoid"),
    ("GetStatuses", "Humanoid"),
    ("AddCustomStatus", "Humanoid"),
    ("RemoveCustomStatus", "Humanoid"),
    ("HasCustomStatus", "Humanoid"),
    ("GetAppliedDescription", "Humanoid"),
    ("GetRelativeVelocityAtFloor", "Humanoid"),
    ("ReplaceBodyPartR15", "Humanoid"),
    ("BuildRigFromAttachments", "Humanoid"),
    ("SetStateEnabled", "Humanoid"),
    ("GetStateEnabled", "Humanoid"),
    ("GetCanCollideOnDeath", "Humanoid"),
    ("GetState", "Humanoid"),
    ("ChangeState", "Humanoid"),
    ("TakeDamage", "Humanoid"),
    ("MoveTo", "Humanoid"),
    // Animator / AnimationController / AnimationTrack
    ("GetTrackByAnimationId", "Animator"),
    ("StepAnimations", "Animator"),
    ("ApplyJointVelocities", "Animator"),
    ("RegisterEvaluationParallelCallback", "Animator"),
    ("GetPlayingAnimationTracks", "AnimationController"),
    ("GetParameter", "AnimationTrack"),
    ("SetParameter", "AnimationTrack"),
    ("GetParameterDefaults", "AnimationTrack"),
    ("GetTargetNames", "AnimationTrack"),
    ("GetTargetInstance", "AnimationTrack"),
    ("SetTargetInstance", "AnimationTrack"),
    // Providers
    ("RegisterAnimationClip", "AnimationClipProvider"),
    ("RegisterActiveAnimationClip", "AnimationClipProvider"),
    ("GetClipEvaluatorAsync", "AnimationClipProvider"),
    // AnimationNodeDefinition / AnimationRigData
    ("AddInputPin", "AnimationNodeDefinition"),
    ("RemoveInputPin", "AnimationNodeDefinition"),
    ("GetOrderedInputPinNames", "AnimationNodeDefinition"),
    ("SetOrderedInputPinNames", "AnimationNodeDefinition"),
    ("LoadFromModel", "AnimationRigData"),
    // Keyframes
    ("AddPose", "Keyframe"),
    ("RemovePose", "Keyframe"),
    ("GetPoses", "Keyframe"),
    ("AddMarker", "Keyframe"),
    ("RemoveMarker", "Keyframe"),
    ("GetMarkers", "Keyframe"),
    ("AddKeyframe", "KeyframeSequence"),
    ("RemoveKeyframe", "KeyframeSequence"),
    ("GetKeyframes", "KeyframeSequence"),
    ("AddSubPose", "Pose"),
    ("RemoveSubPose", "Pose"),
    ("GetSubPoses", "Pose"),
    // Curves
    ("GetKeys", "FloatCurve"),
    ("GetKeyAtIndex", "FloatCurve"),
    ("GetKeyIndicesAtTime", "FloatCurve"),
    ("GetValueAtTime", "FloatCurve"),
    ("InsertKey", "FloatCurve"),
    ("RemoveKeyAtIndex", "FloatCurve"),
    ("SetKeys", "FloatCurve"),
    ("GetKeys", "RotationCurve"),
    ("GetKeyAtIndex", "RotationCurve"),
    ("GetKeyIndicesAtTime", "RotationCurve"),
    ("GetValueAtTime", "RotationCurve"),
    ("InsertKey", "RotationCurve"),
    ("RemoveKeyAtIndex", "RotationCurve"),
    ("SetKeys", "RotationCurve"),
    ("GetKeys", "ValueCurve"),
    ("GetKeyAtIndex", "ValueCurve"),
    ("GetKeyIndicesAtTime", "ValueCurve"),
    ("GetValueAtTime", "ValueCurve"),
    ("InsertKey", "ValueCurve"),
    ("InsertKeyValue", "ValueCurve"),
    ("RemoveKeyAtIndex", "ValueCurve"),
    ("SetKeys", "ValueCurve"),
    ("GetMarkers", "MarkerCurve"),
    ("GetMarkerAtIndex", "MarkerCurve"),
    ("InsertMarkerAtTime", "MarkerCurve"),
    ("RemoveMarkerAtIndex", "MarkerCurve"),
    ("X", "EulerRotationCurve"),
    ("Y", "EulerRotationCurve"),
    ("Z", "EulerRotationCurve"),
    ("GetAnglesAtTime", "EulerRotationCurve"),
    ("GetRotationAtTime", "EulerRotationCurve"),
    ("X", "Vector3Curve"),
    ("Y", "Vector3Curve"),
    ("Z", "Vector3Curve"),
    ("GetValueAtTime", "Vector3Curve"),
    ("GetComponentCurves", "CompositeValueCurve"),
    ("GetValueAtTime", "CompositeValueCurve"),
    // IKControl / Motor
    ("GetChainCount", "IKControl"),
    ("GetChainLength", "IKControl"),
    ("GetNodeLocalCFrame", "IKControl"),
    ("GetNodeWorldCFrame", "IKControl"),
    ("GetRawFinalTarget", "IKControl"),
    ("GetSmoothedFinalTarget", "IKControl"),
    ("SetDesiredAngle", "Motor"),
];

/// Methods that yield, written in Luau and set in `__rs_lua_methods`
/// (anim_lib.luau's YIELDING table) so they run on the calling thread.
pub const LUA_METHODS: &[(&str, &str)] = &[
    ("PlayEmote", "Humanoid"),
    ("PlayEmoteAndGetAnimTrackById", "Humanoid"),
    ("PlayEmoteAsync", "Humanoid"),
    ("ApplyAvatarRulesAsync", "Humanoid"),
    ("GetAnimationClipAsync", "AnimationClipProvider"),
    ("GetAnimations", "AnimationClipProvider"),
    ("GetAnimationsAsync", "AnimationClipProvider"),
    ("GetAnimations", "KeyframeSequenceProvider"),
    ("GetAnimationsAsync", "KeyframeSequenceProvider"),
];

/// Events this domain adds. The status events and the tracker events
/// exist in Studio and never fire there (dead status API; no tracker
/// device); InputPinsChanged fires on every pin call.
pub const EVENTS: &[(&str, &str)] = &[
    ("StatusAdded", "Humanoid"),
    ("StatusRemoved", "Humanoid"),
    ("CustomStatusAdded", "Humanoid"),
    ("CustomStatusRemoved", "Humanoid"),
    ("InputPinsChanged", "AnimationNodeDefinition"),
    ("TrackerError", "RTAnimationTracker"),
    ("TrackerPrompt", "RTAnimationTracker"),
];

/// Per-Lua-state animation state.
#[derive(Default)]
struct AnimState {
    frame: u64,
    doc_id: u64,
    tree_rev: u64,
    dirty: bool,
    scanned: bool,
    motors: Vec<Ref>,
    iks: Vec<Ref>,
    ik: HashMap<Ref, anim_ik::IkState>,
    /// Motors and IKControls, kept from the document's change journal.
    index: Option<rustudio_core::doc::ClassIndex>,
    /// Humanoids an AvatarCollisionRules was applied to (ApplyAvatarRulesAsync,
    /// anim_lib.luau): whether it made the single avatar collider, and the
    /// rules' BodyPartsCollidableOnDeath.
    collision_rules: HashMap<Ref, (bool, bool)>,
}

/// R15 body parts and HumanoidRootPart recognised by Humanoid:GetCanCollideOnDeath.
const DEATH_BODY_PARTS: [&str; 16] = [
    "Head", "UpperTorso", "LowerTorso", "LeftFoot", "LeftLowerLeg", "LeftUpperLeg", "RightFoot",
    "RightLowerLeg", "RightUpperLeg", "LeftHand", "LeftLowerArm", "LeftUpperArm", "RightHand",
    "RightLowerArm", "RightUpperArm", "HumanoidRootPart",
];

/// Humanoid:GetCanCollideOnDeath's answer when the Avatar Settings rules
/// decide it (`None` falls back to the caller's default): only an R15
/// humanoid's own body parts (direct children of its model, by name) are
/// decided, and only once collision rules were applied; with the single
/// collider they take `BodyPartsCollidableOnDeath`, without it `false` when
/// that is off and the fallback when on; `HumanoidRootPart` is `false`
/// whenever the rules decide.
fn can_collide_on_death(
    d: &rustudio_core::doc::Document,
    h: Ref,
    part: Ref,
    rules: Option<(bool, bool)>,
) -> Option<bool> {
    let (single, collidable) = rules?;
    let r15 = matches!(d.prop(h, "RigType"), Some(Variant::Enum(e)) if e.to_u32() == 1);
    let model = d.dom.get_by_ref(h)?.parent();
    let p = d.dom.get_by_ref(part)?;
    if !r15 || model.is_none() || p.parent() != model || !rustudio_core::doc::is_a(&p.class, "BasePart") {
        return None;
    }
    if !DEATH_BODY_PARTS.contains(&p.name.as_str()) {
        return None;
    }
    let decided = if single { Some(collidable) } else { (!collidable).then_some(false) };
    if p.name == "HumanoidRootPart" {
        return decided.map(|_| false);
    }
    decided
}

fn state(lua: &Lua) -> mlua::AppDataRefMut<'_, AnimState> {
    if lua.app_data_ref::<AnimState>().is_none() {
        lua.set_app_data(AnimState::default());
    }
    lua.app_data_mut::<AnimState>().expect("anim state")
}

fn mine(class: &str, name: &str) -> bool {
    METHODS
        .iter()
        .any(|(m, b)| *m == name && rustudio_core::doc::is_a(class, b))
}

pub fn call(lua: &Lua, name: &str, this: Ref, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    let class = world(lua).ok()?.d().class_of(this)?;
    if !mine(&class, name) {
        return None;
    }
    Some(call_inner(lua, name, this, &class, args))
}

fn arg_at(args: &MultiValue, i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Nil)
}

/// Per-Humanoid state machine data (adapted from roblox-engine-emulator
/// world/humanoid.rs).
#[derive(Clone, Default)]
struct HumKept {
    fresh: bool,
    owned: bool,
    healthy: [bool; 2],
    asked: Option<&'static str>,
    lived: bool,
    neck: bool,
    /// Cached `(torso, head, joint)` connecting Torso/UpperTorso to Head so
    /// `step_humanoids` verifies neck integrity in O(1) instead of walking all
    /// descendants of every character model each frame.
    neck_joint: Option<(Ref, Ref, Ref)>,
    unevaluated: Option<&'static str>,
    was_in_ws: bool,
    state: Option<&'static str>,
}

#[derive(Default)]
struct HumStore {
    doc_id: u64,
    kept: HashMap<Ref, HumKept>,
    physics_hums: std::collections::HashSet<Ref>,
    /// Cached `Humanoid` descendants under `Workspace` (outside `WorldModel`),
    /// incrementally refreshed from the document journal only when `tree_revision`
    /// changes instead of scanning all Workspace instances twice per frame.
    ws_ref: Option<Ref>,
    ws_tree_rev: u64,
    ws_journal: u64,
    ws_hums: Vec<Ref>,
    ws_hums_ready: bool,
}

impl HumStore {
    fn update_ws_hums(&mut self, d: &rustudio_core::doc::Document) {
        let ws = d.workspace();
        let same_ws = self.ws_hums_ready && self.ws_ref == ws;
        if same_ws && self.ws_tree_rev == d.tree_revision {
            // No Mark::Tree was emitted since ws_journal; keep the cursor at
            // the journal tail so high-frequency CFrame marks cannot evict it.
            self.ws_journal = d.journal_end();
            return;
        }
        let marks = if same_ws { d.marks_since(self.ws_journal) } else { None };
        self.ws_journal = d.journal_end();
        self.ws_ref = ws;
        self.ws_tree_rev = d.tree_revision;
        self.ws_hums_ready = true;
        let Some(ws) = ws else {
            self.ws_hums.clear();
            return;
        };
        if let Some(marks) = marks {
            self.ws_hums.retain(|&h| {
                d.dom.get_by_ref(h).is_some_and(|i| i.class == "Humanoid") && hum_in_workspace(d, h)
            });
            let mut seen: std::collections::HashSet<Ref> = self.ws_hums.iter().copied().collect();
            for mark in marks {
                if let rustudio_core::doc::Mark::Tree(r) = *mark {
                    if !d.exists(r) || !d.is_ancestor(ws, r) {
                        continue;
                    }
                    // Walk newly attached subtree, skipping WorldModel branches.
                    let mut stack = vec![r];
                    while let Some(cur) = stack.pop() {
                        let Some(inst) = d.dom.get_by_ref(cur) else { continue };
                        if inst.class == "WorldModel" {
                            continue;
                        }
                        if inst.class == "Humanoid" && hum_in_workspace(d, cur) && seen.insert(cur) {
                            self.ws_hums.push(cur);
                        }
                        stack.extend(inst.children().iter().rev().copied());
                    }
                }
            }
            return;
        }
        self.ws_hums.clear();
        let mut stack = vec![ws];
        while let Some(cur) = stack.pop() {
            let Some(inst) = d.dom.get_by_ref(cur) else { continue };
            if inst.class == "WorldModel" {
                continue;
            }
            if inst.class == "Humanoid" && cur != ws {
                self.ws_hums.push(cur);
            }
            stack.extend(inst.children().iter().rev().copied());
        }
    }
}

/// Checks if `joint` connects `torso` and `head` inside `model` using direct
/// property lookups (zero reflection overhead).
#[inline]
fn joint_connects_neck(d: &rustudio_core::doc::Document, joint: Ref, torso: Ref, head: Ref) -> bool {
    let Some(desc) = d.dom.get_by_ref(joint) else { return false };
    let cls = desc.class.as_str();
    if matches!(desc.properties.get(&rustudio_core::ukey!("Enabled")), Some(Variant::Bool(false))) {
        return false;
    }
    let (p0, p1) = if rustudio_core::doc::is_a(cls, "JointInstance") || cls == "WeldConstraint" {
        let p0 = match desc.properties.get(&rustudio_core::ukey!("Part0")) {
            Some(Variant::Ref(r)) if r.is_some() => Some(*r),
            _ => None,
        };
        let p1 = match desc.properties.get(&rustudio_core::ukey!("Part1")) {
            Some(Variant::Ref(r)) if r.is_some() => Some(*r),
            _ => None,
        };
        (p0, p1)
    } else if matches!(
        cls,
        "RigidConstraint"
            | "BallSocketConstraint"
            | "HingeConstraint"
            | "UniversalConstraint"
            | "CylindricalConstraint"
            | "PrismaticConstraint"
            | "RodConstraint"
            | "RopeConstraint"
            | "AnimationConstraint"
    ) {
        let ap = |k: rbx_dom_weak::Ustr| match desc.properties.get(&k) {
            Some(Variant::Ref(a)) if a.is_some() => rustudio_core::body::attachment_part(d, *a),
            _ => None,
        };
        (ap(rustudio_core::ukey!("Attachment0")), ap(rustudio_core::ukey!("Attachment1")))
    } else {
        (None, None)
    };
    (p0 == Some(torso) && p1 == Some(head)) || (p0 == Some(head) && p1 == Some(torso))
}

/// Finds a neck joint connecting `torso` and `head` under `model`, verifying
/// `cached` in O(1) first, then checking `torso`/`head`/`model` direct children
/// before falling back to a full descendant walk.
pub fn find_neck_joint(
    d: &rustudio_core::doc::Document,
    model: Ref,
    r15: bool,
    cached: Option<(Ref, Ref, Ref)>,
) -> Option<(Ref, Ref, Ref)> {
    let torso_name = if r15 { "UpperTorso" } else { "Torso" };
    if let Some((ct, ch, cj)) = cached {
        let ok = d.dom.get_by_ref(ct).is_some_and(|i| i.parent() == model && i.name == torso_name)
            && d.dom.get_by_ref(ch).is_some_and(|i| i.parent() == model && i.name == "Head")
            && d.exists(cj)
            && d.is_ancestor(model, cj)
            && joint_connects_neck(d, cj, ct, ch);
        if ok {
            return Some((ct, ch, cj));
        }
    }
    let pinst = d.dom.get_by_ref(model)?;
    let mut torso = None;
    let mut head = None;
    for &c in pinst.children() {
        let Some(ci) = d.dom.get_by_ref(c) else { continue };
        if torso.is_none() && ci.name == torso_name && rustudio_core::doc::is_a(ci.class.as_str(), "BasePart") {
            torso = Some(c);
        } else if head.is_none() && ci.name == "Head" && rustudio_core::doc::is_a(ci.class.as_str(), "BasePart") {
            head = Some(c);
        }
        if torso.is_some() && head.is_some() {
            break;
        }
    }
    let (torso, head) = (torso?, head?);
    // Common case: Neck Motor6D is a direct child of Torso, Head, or the Model.
    for container in [torso, head, model] {
        if let Some(ci) = d.dom.get_by_ref(container) {
            for &c in ci.children() {
                if joint_connects_neck(d, c, torso, head) {
                    return Some((torso, head, c));
                }
            }
        }
    }
    for desc in d.dom.descendants_of(model) {
        let r = desc.referent();
        if joint_connects_neck(d, r, torso, head) {
            return Some((torso, head, r));
        }
    }
    None
}

/// Registers Humanoids currently simulated by the 3D physics controller
/// (`play_humanoid.rs` / `play_npc.rs`) so `step_humanoids` does not overwrite
/// their physics states (`Swimming`, `Climbing`, `Seated`, `Dead`, etc.) and
/// `GetState` reads `World.humanoid_states`.
pub fn set_physics_humanoids(lua: &Lua, hums: impl IntoIterator<Item = Ref>) {
    let _ = with_hums(lua, |st| {
        st.physics_hums.clear();
        st.physics_hums.extend(hums);
    });
}

/// Drops the state machine data of Humanoids the collector freed
/// (`Runtime::collect`).
pub fn forget_freed(lua: &Lua, freed: &[Ref]) {
    if let Some(mut st) = lua.app_data_mut::<HumStore>() {
        for r in freed {
            st.kept.remove(r);
        }
    }
}

fn with_hums<R>(lua: &Lua, f: impl FnOnce(&mut HumStore) -> R) -> mlua::Result<R> {
    let doc_id = world(lua)?.d().id;
    if lua.app_data_ref::<HumStore>().is_none() {
        lua.set_app_data(HumStore { doc_id, ..Default::default() });
    }
    let mut st = lua.app_data_mut::<HumStore>().expect("HumStore");
    if st.doc_id != doc_id {
        *st = HumStore { doc_id, ..Default::default() };
    }
    Ok(f(&mut st))
}

fn hum_in_workspace(d: &rustudio_core::doc::Document, hum: Ref) -> bool {
    let Some(ws) = d.workspace() else { return false };
    let mut cur = d.dom.get_by_ref(hum).map_or(Ref::none(), |i| i.parent());
    while cur.is_some() {
        if cur == ws {
            return true;
        }
        let Some(inst) = d.dom.get_by_ref(cur) else { return false };
        if inst.class == "WorldModel" {
            return false;
        }
        cur = inst.parent();
    }
    false
}

fn hum_root(d: &rustudio_core::doc::Document, hum: Ref) -> Option<Ref> {
    let parent = d.dom.get_by_ref(hum)?.parent();
    if parent.is_none() {
        return None;
    }
    let pinst = d.dom.get_by_ref(parent)?;
    let part_named = |target: &str| {
        pinst.children().iter().copied().find(|&c| {
            d.dom.get_by_ref(c).is_some_and(|ci| {
                ci.name == target && rustudio_core::doc::is_a(ci.class.as_str(), "BasePart")
            })
        })
    };
    if let Some(hrp) = part_named("HumanoidRootPart") {
        return Some(hrp);
    }
    let r15 = rustudio_render::scene::enum_u32(d.prop(hum, "RigType")) == Some(1);
    part_named(if r15 { "UpperTorso" } else { "Torso" })
}

fn hum_root_free(d: &rustudio_core::doc::Document, root: Ref) -> bool {
    let Some(rinst) = d.dom.get_by_ref(root) else { return true };
    if matches!(rinst.properties.get(&rustudio_core::ukey!("Anchored")), Some(Variant::Bool(true))) {
        return false;
    }
    let parent = rinst.parent();
    if parent.is_none() || Some(parent) == d.workspace() {
        return true;
    }
    if d.dom.get_by_ref(parent).is_none() {
        return true;
    }
    let p0_key = rustudio_core::ukey!("Part0");
    let p1_key = rustudio_core::ukey!("Part1");
    let anch_key = rustudio_core::ukey!("Anchored");
    // Check connected parts in the character model via joints.
    for desc in d.dom.descendants_of(parent) {
        if rustudio_core::doc::is_a(desc.class.as_str(), "JointInstance") {
            let p0 = match desc.properties.get(&p0_key) {
                Some(Variant::Ref(r)) if r.is_some() => Some(*r),
                _ => None,
            };
            let p1 = match desc.properties.get(&p1_key) {
                Some(Variant::Ref(r)) if r.is_some() => Some(*r),
                _ => None,
            };
            if p0 == Some(root) || p1 == Some(root) {
                for pr in [p0, p1].into_iter().flatten() {
                    if d.dom
                        .get_by_ref(pr)
                        .is_some_and(|pi| matches!(pi.properties.get(&anch_key), Some(Variant::Bool(true))))
                    {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn hum_protected(d: &rustudio_core::doc::Document, hum: Ref) -> bool {
    let Some(root) = hum_root(d, hum) else { return false };
    let ws = d.workspace();
    let mut cur = root;
    while cur.is_some() && Some(cur) != ws {
        if let Some(inst) = d.dom.get_by_ref(cur) {
            if inst.children().iter().any(|&c| {
                d.dom.get_by_ref(c).is_some_and(|ci| ci.class == "ForceField")
            }) {
                return true;
            }
            cur = inst.parent();
        } else {
            break;
        }
    }
    false
}

fn hum_health(d: &rustudio_core::doc::Document, hum: Ref) -> f32 {
    match d.prop(hum, "Health").or_else(|| d.prop(hum, "Health_XML")) {
        Some(Variant::Float32(h)) => h,
        Some(Variant::Float64(h)) => h as f32,
        _ => hum_max_health(d, hum),
    }
}

/// Never below 0 or NaN (as Studio stores it: mech::setter_clamp), so it
/// can bound a clamp.
fn hum_max_health(d: &rustudio_core::doc::Document, hum: Ref) -> f32 {
    match d.prop(hum, "MaxHealth") {
        Some(Variant::Float32(m)) => m.max(0.0),
        Some(Variant::Float64(m)) => (m as f32).max(0.0),
        _ => 100.0,
    }
}

fn hum_eval_on(d: &rustudio_core::doc::Document, hum: Ref) -> bool {
    !matches!(d.prop(hum, "EvaluateStateMachine"), Some(Variant::Bool(false)))
}

fn hum_state_static(name: &str) -> &'static str {
    match name {
        "FallingDown" => "FallingDown",
        "Ragdoll" => "Ragdoll",
        "GettingUp" => "GettingUp",
        "Jumping" => "Jumping",
        "Swimming" => "Swimming",
        "Freefall" => "Freefall",
        "Flying" => "Flying",
        "Landed" => "Landed",
        "Running" => "Running",
        "RunningNoPhysics" => "RunningNoPhysics",
        "StrafingNoPhysics" => "StrafingNoPhysics",
        "Climbing" => "Climbing",
        "Seated" => "Seated",
        "PlatformStanding" => "PlatformStanding",
        "Dead" => "Dead",
        "Physics" => "Physics",
        _ => "None",
    }
}

fn hum_state_arg(args: &MultiValue, at: usize, default: Option<&'static str>) -> mlua::Result<&'static str> {
    let v = arg_at(args, at);
    if matches!(v, Value::Nil) {
        return match default {
            Some(s) => Ok(s),
            None => Err(rt_err(format!("Argument {at} missing or nil"))),
        };
    }
    match &v {
        Value::UserData(_) => {
            if let Some(e) = opt_ud::<crate::ltypes::LEnumItem>(&v) {
                if e.enum_type == "HumanoidStateType" {
                    return Ok(hum_state_static(&e.name));
                }
            }
            Err(rt_err(format!(
                "Unable to cast {} to HumanoidStateType",
                crate::runtime::ext::cast_type_name(&v)
            )))
        }
        Value::Integer(n) => u32::try_from(*n)
            .ok()
            .and_then(|u| crate::ltypes::LEnumItem::from_value("HumanoidStateType", u))
            .map(|e| hum_state_static(&e.name))
            .ok_or_else(|| rt_err("Unable to cast double to HumanoidStateType")),
        Value::Number(n) => {
            if n.is_finite() {
                let tr = n.trunc() as i64;
                if let Some(e) = u32::try_from(tr)
                    .ok()
                    .and_then(|u| crate::ltypes::LEnumItem::from_value("HumanoidStateType", u))
                {
                    return Ok(hum_state_static(&e.name));
                }
            }
            Err(rt_err("Unable to cast double to HumanoidStateType"))
        }
        Value::String(s) => {
            let text = s.to_string_lossy();
            Ok(crate::ltypes::LEnumItem::from_name("HumanoidStateType", &text)
                .map(|e| hum_state_static(&e.name))
                .unwrap_or("None"))
        }
        other => Err(rt_err(format!(
            "Unable to cast {} to HumanoidStateType",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn hum_switch_arg(args: &MultiValue, at: usize) -> mlua::Result<bool> {
    let v = arg_at(args, at);
    match &v {
        Value::Nil => Err(rt_err(format!("Argument {at} missing or nil"))),
        Value::Boolean(b) => Ok(*b),
        Value::Number(n) => Ok(*n != 0.0),
        Value::Integer(n) => Ok(*n != 0),
        Value::String(s) => {
            let b = s.as_bytes();
            if b.eq_ignore_ascii_case(b"true") {
                Ok(true)
            } else if b.eq_ignore_ascii_case(b"false") {
                Ok(false)
            } else {
                Err(rt_err("Unable to cast string to bool"))
            }
        }
        other => Err(rt_err(format!(
            "Unable to cast {} to bool",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn hum_float_arg(lua: &Lua, args: &MultiValue, at: usize) -> mlua::Result<f32> {
    let v = arg_at(args, at);
    match &v {
        Value::Nil => Err(rt_err(format!("Argument {at} missing or nil"))),
        Value::Number(n) => Ok(*n as f32),
        Value::Integer(n) => Ok(*n as f32),
        Value::Boolean(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(_) => match lua.coerce_number(v.clone())? {
            Some(n) => Ok(n as f32),
            None => Err(rt_err("Unable to cast string to float")),
        },
        other => Err(rt_err(format!(
            "Unable to cast {} to float",
            crate::runtime::ext::cast_type_name(other)
        ))),
    }
}

fn fire_hum_state_events(lua: &Lua, hum: Ref, from: &'static str, to: &'static str) -> mlua::Result<()> {
    let fire_one = |ev: &str, active: bool| -> mlua::Result<()> {
        let args = match ev {
            "Died" => vec![],
            "Running" | "Climbing" | "Swimming" => vec![Value::Number(0.0)],
            _ => vec![Value::Boolean(active)],
        };
        world(lua)?.fire(hum, ev, args);
        Ok(())
    };
    let state_event = |s: &str| -> Option<&'static str> {
        match s {
            "FallingDown" => Some("FallingDown"),
            "Ragdoll" | "Physics" => Some("Ragdoll"),
            "GettingUp" => Some("GettingUp"),
            "Jumping" => Some("Jumping"),
            "Swimming" => Some("Swimming"),
            "Freefall" => Some("FreeFalling"),
            "Running" => Some("Running"),
            "Climbing" => Some("Climbing"),
            "Seated" => Some("Seated"),
            "PlatformStanding" => Some("PlatformStanding"),
            "Dead" => Some("Died"),
            _ => None,
        }
    };
    if let Some(ev) = state_event(from) {
        if from == "Seated" {
            world(lua)?.fire(hum, "Seated", vec![Value::Boolean(false), Value::Nil]);
        } else if from == "Died" || from == "Dead" {
            fire_one("Died", false)?;
        } else {
            fire_one(ev, false)?;
        }
    }
    if let Some(ev) = state_event(to) {
        if to == "Seated" {
            world(lua)?.fire(hum, "Seated", vec![Value::Boolean(true), Value::Nil]);
        } else {
            fire_one(ev, true)?;
        }
    }
    if let (Some(fe), Some(te)) = (
        crate::ltypes::LEnumItem::from_name("HumanoidStateType", from),
        crate::ltypes::LEnumItem::from_name("HumanoidStateType", to),
    ) {
        let fv = crate::ltypes::enum_value(lua, fe)?;
        let tv = crate::ltypes::enum_value(lua, te)?;
        world(lua)?.fire(hum, "StateChanged", vec![fv, tv]);
    }
    Ok(())
}

fn step_humanoids(lua: &Lua, _dt: f64) -> mlua::Result<()> {
    if lua.app_data_ref::<HumStore>().is_none() {
        lua.set_app_data(HumStore::default());
    }
    let hums: Vec<Ref> = {
        let w = match world(lua) {
            Ok(w) => w,
            Err(_) => return Ok(()),
        };
        let d = w.d();
        let doc_id = d.id;
        let mut st = lua.app_data_mut::<HumStore>().expect("HumStore");
        if st.doc_id != doc_id {
            *st = HumStore { doc_id, ..Default::default() };
        }
        st.update_ws_hums(d);
        if st.ws_hums.is_empty() {
            return Ok(());
        }
        if st.physics_hums.is_empty() {
            st.ws_hums.clone()
        } else {
            st.ws_hums
                .iter()
                .copied()
                .filter(|h| !st.physics_hums.contains(h))
                .collect()
        }
    };
    if hums.is_empty() {
        return Ok(());
    }
    for h in hums {
        let cached_neck = with_hums(lua, |st| st.kept.get(&h).and_then(|k| k.neck_joint))?;
        let (eval_on, root, health, jump_set, sit_set, ps_set, break_joints, requires_neck, found_neck, jump_ok, side, cur_state, dead_disabled, fall_disabled, jump_disabled, sit_disabled, ps_disabled) = {
            let w = world(lua)?;
            let d = w.d();
            let eval_on = hum_eval_on(d, h);
            if !eval_on {
                continue;
            }
            let root = hum_root(d, h);
            let health = hum_health(d, h);
            let props = d.dom.get_by_ref(h).map(|i| &i.properties);
            let jump_set = matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("Jump"))), Some(Variant::Bool(true)));
            let sit_set = matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("Sit"))), Some(Variant::Bool(true)));
            let ps_set = matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("PlatformStand"))), Some(Variant::Bool(true)));
            let break_joints = !matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("BreakJointsOnDeath"))), Some(Variant::Bool(false)));
            let requires_neck = !matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("RequiresNeck"))), Some(Variant::Bool(false)));
            let found_neck = if requires_neck && root.is_some() {
                let parent = d.dom.get_by_ref(h).map(|i| i.parent()).unwrap_or(Ref::none());
                let r15 = rustudio_render::scene::enum_u32(props.and_then(|p| p.get(&rustudio_core::ukey!("RigType"))).cloned()) == Some(1);
                find_neck_joint(d, parent, r15, cached_neck)
            } else {
                None
            };
            let use_jp = !matches!(props.and_then(|p| p.get(&rustudio_core::ukey!("UseJumpPower"))), Some(Variant::Bool(false)));
            let jp = match props.and_then(|p| p.get(&rustudio_core::ukey!("JumpPower"))) {
                Some(Variant::Float32(v)) => *v,
                _ => 50.0,
            };
            let jh = match props.and_then(|p| p.get(&rustudio_core::ukey!("JumpHeight"))) {
                Some(Variant::Float32(v)) => *v,
                _ => 7.2,
            };
            let jump_ok = if use_jp { jp > 0.0 } else { jh > 0.0 };
            let cur = w.humanoid_states.get(&h).copied().unwrap_or("Running");
            let dis = w.states_disabled.get(&h);
            let dead_dis = dis.is_some_and(|s| s.contains("Dead"));
            let fall_dis = dis.is_some_and(|s| s.contains("FallingDown"));
            let jump_dis = dis.is_some_and(|s| s.contains("Jumping"));
            let sit_dis = dis.is_some_and(|s| s.contains("Seated"));
            let ps_dis = dis.is_some_and(|s| s.contains("PlatformStanding"));
            (eval_on, root, health, jump_set, sit_set, ps_set, break_joints, requires_neck, found_neck, jump_ok, w.side, cur, dead_dis, fall_dis, jump_dis, sit_dis, ps_dis)
        };
        let _ = eval_on;
        let has_neck = found_neck.is_some();
        let free_now = match root {
            Some(r) => {
                let w = world(lua)?;
                hum_root_free(w.d(), r)
            }
            None => false,
        };
        let (fresh, owned, was_healthy, lived, lost_neck, asked, kept_state) = with_hums(lua, |st| {
            let k = st.kept.entry(h).or_insert_with(|| HumKept {
                fresh: true,
                was_in_ws: true,
                state: Some("Running"),
                ..Default::default()
            });
            if !k.was_in_ws {
                k.fresh = true;
                k.was_in_ws = true;
                k.state = Some("Running");
                k.owned = false;
                k.neck = false;
                k.neck_joint = None;
            }
            if free_now {
                k.owned = true;
            }
            let lost_neck = k.neck && !has_neck && requires_neck;
            k.neck = has_neck;
            k.neck_joint = found_neck;
            if root.is_some() && health > 0.0 {
                k.lived = true;
            }
            let prev_healthy = k.healthy[1];
            k.healthy = [prev_healthy, root.is_some() && health > 0.0];
            let moves = k.owned && root.is_some();
            let asked = k.asked.take().filter(|_| moves);
            let fresh = if root.is_none() && k.fresh {
                false
            } else {
                std::mem::take(&mut k.fresh)
            };
            (fresh, k.owned, prev_healthy, k.lived, lost_neck, asked, k.state)
        })?;
        let cur_state = kept_state.unwrap_or(cur_state);
        let moves = owned && root.is_some();
        let mut next: Option<&'static str> = None;
        if let Some(req) = asked {
            let norm = match req {
                "RunningNoPhysics" | "StrafingNoPhysics" => "Running",
                other => other,
            };
            if norm != "None" && norm != cur_state {
                next = Some(norm);
            }
        }
        if next.is_none() && cur_state != "Dead" {
            if ((lived && health <= 0.0) || lost_neck) && !dead_disabled && (moves || side == Side::Server) {
                next = Some("Dead");
            } else if root.is_some() {
                if jump_set
                    && moves
                    && free_now
                    && matches!(cur_state, "Running" | "Seated" | "PlatformStanding")
                    && !jump_disabled
                    && jump_ok
                {
                    next = Some("Jumping");
                } else {
                    let seat = sit_set && !sit_disabled;
                    let stand = ps_set && !ps_disabled;
                    next = match cur_state {
                        "Physics" => None,
                        "Seated" if moves && stand => Some("PlatformStanding"),
                        "Seated" if moves && !sit_set => Some("Running"),
                        "Seated" if !sit_set && stand => Some("PlatformStanding"),
                        "Seated" => None,
                        "PlatformStanding" if seat => Some("Seated"),
                        "PlatformStanding" if moves && !ps_set => Some("Running"),
                        "PlatformStanding" => None,
                        _ if seat => Some("Seated"),
                        _ if stand => Some("PlatformStanding"),
                        _ if !owned && cur_state == "Running" && !fall_disabled => Some("FallingDown"),
                        _ if !moves => None,
                        "GettingUp" | "Climbing" => Some("Running"),
                        "Jumping" => Some("Freefall"),
                        "Swimming" => Some("GettingUp"),
                        _ => None,
                    };
                }
            }
        }
        let _ = fresh;
        if let Some(to) = next {
            if (cur_state == "Seated" || to == "Dead") && sit_set {
                store_prop(lua, h, "Sit", Variant::Bool(false))?;
            }
            if (cur_state == "PlatformStanding" || to == "Dead") && ps_set {
                store_prop(lua, h, "PlatformStand", Variant::Bool(false))?;
            }
            if jump_set {
                store_prop(lua, h, "Jump", Variant::Bool(false))?;
            }
            if to == "Dead" {
                if health > 0.0 {
                    store_prop(lua, h, "Health", Variant::Float32(0.0))?;
                    world(lua)?.fire(h, "HealthChanged", vec![Value::Number(0.0)]);
                }
                if break_joints && was_healthy && moves {
                    let parent = world(lua)?.d().dom.get_by_ref(h).map(|i| i.parent());
                    if let Some(model) = parent {
                        if model.is_some() {
                            let joints: Vec<Ref> = {
                                let w = world(lua)?;
                                let d = w.d();
                                d.dom
                                    .descendants_of(model)
                                    .filter(|i| rustudio_core::doc::is_a(i.class.as_str(), "JointInstance"))
                                    .map(|i| i.referent())
                                    .collect()
                            };
                            for j in joints {
                                if world(lua)?.d().exists(j) {
                                    let _ = set_parent(lua, j, Ref::none());
                                }
                            }
                        }
                    }
                }
                if side == Side::Server && health < 0.0 {
                    store_prop(lua, h, "Health", Variant::Float32(0.0))?;
                    world(lua)?.fire(h, "HealthChanged", vec![Value::Number(0.0)]);
                }
            }
            with_hums(lua, |st| {
                if let Some(k) = st.kept.get_mut(&h) {
                    k.state = Some(to);
                }
            })?;
            world(lua)?.humanoid_states.insert(h, to);
            fire_hum_state_events(lua, h, cur_state, to)?;
        }
    }
    Ok(())
}

/// Drops a Humanoid's per-Ref runtime state (SetStateEnabled, the state
/// machine's data): a copy Instance:Clone recycles from a rolled-back
/// prediction (runtime.rs) keeps its Ref but starts like a fresh copy.
pub fn forget_recycled(lua: &Lua, hum: Ref) {
    if let Ok(mut w) = world(lua) {
        w.states_disabled.remove(&hum);
        w.humanoid_states.remove(&hum);
    }
    let _ = with_hums(lua, |st| st.kept.remove(&hum));
}

/// Non-serialized runtime Humanoid properties reset on Clone (Studio
/// parity): Instance:Clone (runtime.rs) calls this on the copy.
pub fn reset_cloned_humanoid(inst: &mut rbx_dom_weak::Instance) {
    if inst.class != "Humanoid" {
        return;
    }
    for k in ["WalkToPoint", "WalkToPart", "PlatformStand", "Sit", "Jump", "CameraOffset", "TargetPoint"] {
        inst.properties.remove(&rbx_dom_weak::ustr(k));
    }
}

fn call_inner(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> mlua::Result<MultiValue> {
    match name {
        "GetState" => {
            let state_name = {
                let w = world(lua)?;
                let d = w.d();
                if !hum_eval_on(d, this) {
                    drop(w);
                    with_hums(lua, |st| st.kept.get(&this).and_then(|k| k.unevaluated).unwrap_or("FallingDown"))?
                } else if !hum_in_workspace(d, this) {
                    drop(w);
                    with_hums(lua, |st| {
                        if let Some(k) = st.kept.get_mut(&this) {
                            k.was_in_ws = false;
                            k.fresh = true;
                            k.state = None;
                        }
                    })?;
                    "None"
                } else {
                    let fallback = w.humanoid_states.get(&this).copied().unwrap_or("Running");
                    drop(w);
                    with_hums(lua, |st| {
                        if st.physics_hums.contains(&this) {
                            None
                        } else {
                            st.kept.get(&this).and_then(|k| k.state)
                        }
                    })?
                    .unwrap_or(fallback)
                }
            };
            match crate::ltypes::LEnumItem::from_name("HumanoidStateType", state_name) {
                Some(item) => Ok(MultiValue::from_iter([crate::ltypes::enum_value(lua, item)?])),
                None => Ok(MultiValue::from_iter([Value::Nil])),
            }
        }
        "ChangeState" => {
            let to = hum_state_arg(args, 1, Some("None"))?;
            let (eval_on, in_ws) = {
                let w = world(lua)?;
                (hum_eval_on(w.d(), this), hum_in_workspace(w.d(), this))
            };
            if !eval_on {
                if to != "None" {
                    let from = with_hums(lua, |st| {
                        let k = st.kept.entry(this).or_default();
                        let prev = k.unevaluated.unwrap_or("Running");
                        k.unevaluated = Some(to);
                        prev
                    })?;
                    if to != from {
                        fire_hum_state_events(lua, this, from, to)?;
                    }
                }
                return Ok(MultiValue::new());
            }
            if !in_ws {
                return Ok(MultiValue::new());
            }
            world(lua)?.requests.change_state.push((this, to.to_string()));
            with_hums(lua, |st| {
                st.kept.entry(this).or_insert_with(|| HumKept {
                    fresh: true,
                    was_in_ws: true,
                    ..Default::default()
                }).asked = Some(to);
            })?;
            Ok(MultiValue::new())
        }
        "TakeDamage" => {
            let amount = hum_float_arg(lua, args, 1)?;
            let (server_rootless, protected, old_h) = {
                let w = world(lua)?;
                let d = w.d();
                let rootless = w.side == Side::Server && hum_root(d, this).is_none();
                (rootless, hum_protected(d, this), hum_health(d, this))
            };
            if server_rootless {
                // Preserve existing server rootless unit tests (runtime.rs).
                let shielded = {
                    let w = world(lua)?;
                    let d = w.d();
                    d.dom.get_by_ref(this).map(|i| i.parent())
                        .is_some_and(|p| d.find_child(p, "ForceField").is_some())
                };
                if !shielded && old_h > 0.0 {
                    let next = (old_h - amount).clamp(0.0, hum_max_health(world(lua)?.d(), this));
                    store_prop(lua, this, "Health", Variant::Float32(next))?;
                    if next != old_h {
                        world(lua)?.fire(this, "HealthChanged", vec![Value::Number(f64::from(next))]);
                        if next <= 0.0 {
                            world(lua)?.died.push(this);
                            world(lua)?.fire(this, "Died", vec![]);
                        }
                    }
                }
                return Ok(MultiValue::new());
            }
            if !protected {
                let hurt = old_h - amount;
                let changed = if hurt.is_nan() && old_h.is_nan() { false } else { hurt != old_h };
                if changed {
                    store_prop(lua, this, "Health", Variant::Float32(hurt))?;
                    world(lua)?.fire(this, "HealthChanged", vec![Value::Number(f64::from(hurt))]);
                }
            }
            Ok(MultiValue::new())
        }
        "MoveTo" => {
            let part_val = arg_at(args, 2);
            let part_ref = match &part_val {
                Value::Nil => None,
                other => {
                    let Some(r) = opt_inst(other) else {
                        return Err(rt_err("Unable to cast value to Object"));
                    };
                    Some(r)
                }
            };
            let pt_val = arg_at(args, 1);
            if matches!(pt_val, Value::Nil) {
                return Err(rt_err("Argument 1 missing or nil"));
            }
            let point = match &pt_val {
                Value::Vector(v) => Vec3::new(v.x(), v.y(), v.z()),
                _ => opt_ud::<crate::ltypes::LVector3>(&pt_val)
                    .map(|lv| lv.0)
                    .ok_or_else(|| {
                        rt_err(format!(
                            "Unable to cast {} to Vector3",
                            crate::runtime::ext::cast_type_name(&pt_val)
                        ))
                    })?,
            };
            let (base_part, local) = {
                let w = world(lua)?;
                let d = w.d();
                let bp = part_ref.filter(|&r| {
                    d.class_of(r).is_some_and(|c| rustudio_core::doc::is_a(c.as_str(), "BasePart"))
                });
                let loc = match bp.and_then(|r| rustudio_render::scene::xform_of(d, r)) {
                    Some(xf) => {
                        let off = point - xf.pos;
                        Vec3::new(xf.rot.x_axis.dot(off), xf.rot.y_axis.dot(off), xf.rot.z_axis.dot(off))
                    }
                    None => point,
                };
                (bp, loc)
            };
            let prev_part = match world(lua)?.d().prop(this, "WalkToPart") {
                Some(Variant::Ref(r)) if !r.is_none() => Some(r),
                _ => None,
            };
            if prev_part != base_part {
                store_prop(lua, this, "WalkToPart", Variant::Ref(base_part.unwrap_or(Ref::none())))?;
            }
            let prev_pt = rustudio_render::scene::vec3_of(world(lua)?.d().prop(this, "WalkToPoint"));
            store_prop(
                lua,
                this,
                "WalkToPoint",
                Variant::Vector3(rbx_dom_weak::types::Vector3::new(local.x, local.y, local.z)),
            )?;
            if prev_pt == Some(local) {
                notify_prop_in(lua, this, "WalkToPoint");
            }
            let prev_md = rustudio_render::scene::vec3_of(world(lua)?.d().prop(this, "MoveDirection")).unwrap_or(Vec3::ZERO);
            if prev_md != Vec3::ZERO {
                store_prop(
                    lua,
                    this,
                    "MoveDirection",
                    Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)),
                )?;
            }
            world(lua)?.requests.move_to.push((this, point));
            Ok(MultiValue::new())
        }
        "SetStateEnabled" => {
            // Cast arg 2 (enabled) first, then arg 1 (state), matching Studio.
            let on = hum_switch_arg(args, 2)?;
            let state_name = hum_state_arg(args, 1, None)?;
            if state_name != "None" {
                {
                    let mut w = world(lua)?;
                    let set = w.states_disabled.entry(this).or_default();
                    if on {
                        set.remove(state_name);
                    } else {
                        set.insert(state_name.to_string());
                    }
                    w.requests.state_enabled.push((this, state_name.to_string(), on));
                }
                if let Some(e) = crate::ltypes::LEnumItem::from_name("HumanoidStateType", state_name) {
                    let item = crate::ltypes::enum_value(lua, e)?;
                    world(lua)?.fire(this, "StateEnabledChanged", vec![item, Value::Boolean(on)]);
                }
            }
            Ok(MultiValue::new())
        }
        "GetStateEnabled" => {
            let state_name = hum_state_arg(args, 1, None)?;
            let on = if state_name == "None" {
                true
            } else {
                !world(lua)
                    .ok()
                    .and_then(|w| w.states_disabled.get(&this).map(|s| s.contains(state_name)))
                    .unwrap_or(false)
            };
            Ok(MultiValue::from_iter([Value::Boolean(on)]))
        }
        "GetCanCollideOnDeath" => {
            let part = opt_inst(&arg_at(args, 1))
                .ok_or_else(|| rt_err("GetCanCollideOnDeath must be passed a non-nil part."))?;
            let fallback = !matches!(arg_at(args, 2), Value::Nil | Value::Boolean(false));
            let rules = state(lua).collision_rules.get(&this).copied();
            let w = world(lua)?;
            let v = can_collide_on_death(w.d(), this, part, rules).unwrap_or(fallback);
            Ok(MultiValue::from_iter([Value::Boolean(v)]))
        }
        "SetDesiredAngle" => {
            let v = match arg_at(args, 1) {
                Value::Number(n) => n as f32,
                Value::Integer(n) => n as f32,
                ref v => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to float",
                        anim_types::cast_name(v)
                    )))
                }
            };
            store_prop(lua, this, "DesiredAngle", Variant::Float32(v))?;
            state(lua).dirty = true;
            Ok(MultiValue::new())
        }
        "StepAnimations" => {
            let dt = match arg_at(args, 1) {
                Value::Number(n) => n,
                Value::Integer(n) => n as f64,
                Value::Nil => 0.0,
                ref v => {
                    return Err(rt_err(format!(
                        "Unable to cast {} to float",
                        anim_types::cast_name(v)
                    )))
                }
            };
            anim_tracks::step_animator(lua, this, dt)?;
            Ok(MultiValue::new())
        }
        "ApplyJointVelocities" => {
            apply_joint_velocities(lua, &arg_at(args, 1))?;
            Ok(MultiValue::new())
        }
        "GetChainCount" | "GetChainLength" | "GetNodeLocalCFrame" | "GetNodeWorldCFrame"
        | "GetRawFinalTarget" | "GetSmoothedFinalTarget" => {
            let index = match arg_at(args, 1) {
                Value::Number(n) => n as i64,
                Value::Integer(n) => n as i64,
                Value::String(ref s) => {
                    let txt = s.to_string_lossy();
                    txt.trim().parse::<f64>().map(|n| n as i64).map_err(|_| {
                        rt_err("Unable to cast string to int")
                    })?
                }
                Value::Nil if !name.starts_with("GetNode") => 0,
                Value::Nil => return Err(rt_err("Argument 1 missing or nil")),
                ref v => {
                    let ty = if matches!(v, Value::Table(_)) {
                        "Array".to_string()
                    } else {
                        anim_types::cast_name(v)
                    };
                    return Err(rt_err(format!("Unable to cast {ty} to int")));
                }
            };
            let st = state(lua).ik.get(&this).cloned();
            let w = world(lua)?;
            let v = anim_ik::getter(lua, w.d(), this, st.as_ref(), name, index)?;
            Ok(MultiValue::from_iter([v]))
        }
        _ => {
            let f: Function = lua.named_registry_value("rs_anim_call")?;
            let mut a = MultiValue::new();
            a.push_back(Value::String(lua.create_string(name)?));
            a.push_back(inst_value(lua, this)?);
            a.extend(args.iter().skip(1).cloned());
            f.call(a)
        }
    }
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    match (class, key) {
        ("Animator", "EvaluationThrottled") => return Ok(Some(Value::Boolean(false))),
        ("Animator", "RootMotionWeight") => {
            return Ok(Some(Value::Number(anim_tracks::root_motion(lua, r).1 as f64)));
        }
        // Set when ApplyAvatarRulesAsync makes the single avatar collider,
        // cleared when rules without it remove it.
        ("Humanoid", "UsesAvatarCollider") => {
            let on = state(lua).collision_rules.get(&r).is_some_and(|x| x.0);
            return Ok(Some(Value::Boolean(on)));
        }
        ("Animator", "RootMotion") => {
            return Ok(Some(mlua::IntoLua::into_lua(
                crate::ltypes::LCFrame(anim_tracks::root_motion(lua, r).0),
                lua,
            )?));
        }
        // Studio derives an AnimationConstraint's parts and frames from its
        // attachments.
        ("AnimationConstraint", "Part0" | "Part1" | "C0" | "C1") => {
            let derived = {
                let w = world(lua)?;
                let d = w.d();
                let has_att = matches!(d.prop(r, "Attachment0"), Some(Variant::Ref(a)) if a.is_some());
                if has_att { rustudio_core::body::joint_frames(d, r) } else { None }
            };
            let Some((p0, p1, c0, c1)) = derived else { return Ok(None) };
            return Ok(Some(match key {
                "Part0" => inst_value(lua, p0)?,
                "Part1" => inst_value(lua, p1)?,
                "C0" => mlua::IntoLua::into_lua(crate::ltypes::LCFrame(c0), lua)?,
                _ => mlua::IntoLua::into_lua(crate::ltypes::LCFrame(c1), lua)?,
            }));
        }
        ("Motor6D", "ChildName" | "ParentName") => {
            let full = world(lua)?.full_name(r);
            return Err(rt_err(format!("{key} is not a valid member of Motor6D \"{full}\"")));
        }
        (_, "Active") if rustudio_core::doc::is_a(class, "JointInstance") => {
            let w = world(lua)?;
            if class == "VelocityMotor" {
                return Ok(Some(Value::Boolean(false)));
            }
            let d = w.d();
            if !matches!(class, "Rotate" | "RotateV" | "RotateP") {
                let on = super::world::part::with_graph(d, |g| g.is_rigid_active(d, r));
                return Ok(Some(Value::Boolean(on)));
            }
            if w.mode == RunMode::Edit {
                return Ok(Some(Value::Boolean(false)));
            }
            let part = |k: &str| match d.prop(r, k) {
                Some(Variant::Ref(p))
                    if p.is_some()
                        && d.class_of(p)
                            .is_some_and(|c| rustudio_core::doc::is_a(&c, "BasePart")) =>
                {
                    Some(p)
                }
                _ => None,
            };
            let anchored = |p: Ref| {
                matches!(d.prop(p, "Anchored"), Some(Variant::Bool(true)))
                    || d.class_of(p).is_some_and(|c| c == "Terrain")
            };
            let on = !matches!(d.prop(r, "Enabled"), Some(Variant::Bool(false)))
                && match (d.workspace(), part("Part0"), part("Part1")) {
                    (Some(ws), Some(p0), Some(p1)) => {
                        p0 != p1
                            && d.is_ancestor(ws, r)
                            && d.is_ancestor(ws, p0)
                            && d.is_ancestor(ws, p1)
                            && !(anchored(p0) && anchored(p1))
                    }
                    _ => false,
                };
            return Ok(Some(Value::Boolean(on)));
        }
        ("FloatCurve" | "MarkerCurve" | "RotationCurve", "Length")
        | ("ValueCurve", "Length" | "ValueType")
        | ("KeyframeSequence" | "CurveAnimation" | "AnimationClip" | "AnimationGraphDefinition", "Length")
        | ("RTAnimationTracker", _)
        | ("AnimationStreamTrack", _) => {}
        _ => return Ok(None),
    }
    let f: Function = lua.named_registry_value("rs_anim_props")?;
    let (handled, v): (bool, Value) = f.call((inst_value(lua, r)?, class, key))?;
    Ok(handled.then_some(v))
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    match (class, key) {
        ("Humanoid", "Health") => {
            let server_rootless = {
                let w = world(lua)?;
                w.side == Side::Server && hum_root(w.d(), r).is_none()
            };
            if server_rootless {
                return Ok(false);
            }
            let n = match value {
                Value::Number(v) => *v as f32,
                Value::Integer(v) => *v as f32,
                Value::String(_) => lua.coerce_number(value.clone())?.unwrap_or(0.0) as f32,
                _ => 0.0,
            };
            let (old_h, max_h) = {
                let w = world(lua)?;
                (hum_health(w.d(), r), hum_max_health(w.d(), r))
            };
            let clamped = if n.is_nan() { n } else { n.clamp(0.0, max_h) };
            if clamped > 0.0 {
                with_hums(lua, |st| {
                    st.kept.entry(r).or_insert_with(|| HumKept { fresh: true, ..Default::default() }).lived = true;
                })?;
            }
            if clamped != old_h {
                store_prop(lua, r, "Health", Variant::Float32(clamped))?;
                world(lua)?.fire(r, "HealthChanged", vec![Value::Number(f64::from(clamped))]);
            }
            Ok(true)
        }
        ("Humanoid", "MaxHealth") => {
            let server_rootless = {
                let w = world(lua)?;
                w.side == Side::Server && hum_root(w.d(), r).is_none()
            };
            if server_rootless {
                return Ok(false);
            }
            let n = match value {
                Value::Number(v) => *v as f32,
                Value::Integer(v) => *v as f32,
                Value::String(_) => lua.coerce_number(value.clone())?.unwrap_or(0.0) as f32,
                _ => 0.0,
            };
            let clamped = if n.is_nan() { 0.0 } else { n.max(0.0) };
            // (Compared with the stored value, not hum_max_health's: a place
            // file's -1 or NaN reads as 0 there but must still be replaced.)
            let (old_m, cur_h) = {
                let w = world(lua)?;
                let stored = match w.d().prop(r, "MaxHealth") {
                    Some(Variant::Float32(m)) => m,
                    Some(Variant::Float64(m)) => m as f32,
                    _ => 100.0,
                };
                (stored, hum_health(w.d(), r))
            };
            if clamped != old_m {
                store_prop(lua, r, "MaxHealth", Variant::Float32(clamped))?;
                world(lua)?.fire(r, "HealthChanged", vec![Value::Number(f64::from(cur_h))]);
            }
            Ok(true)
        }
        ("IKControl" | "Motor" | "Motor6D", _) => {
            state(lua).dirty = true;
            Ok(false)
        }
        ("RTAnimationTracker" | "AnimationStreamTrack", _) => {
            let f: Function = lua.named_registry_value("rs_anim_writes")?;
            f.call((inst_value(lua, r)?, class, key, value.clone()))
        }
        _ => Ok(false),
    }
}

pub fn write_acts(class: &str, key: &str) -> bool {
    matches!(
        (class, key),
        ("Motor" | "Motor6D", "DesiredAngle" | "MaxVelocity")
            | ("IKControl", _)
            | ("Motor6D", "Transform")
    )
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    anim_types::install(lua)?;
    anim_tween::install(lua)?;
    anim_tracks::install(lua)?;
    let create = lua.create_function(|lua, class: String| {
        let r = super::super::ext::create_any(lua, &class)?;
        inst_value(lua, r)
    })?;
    let fire = lua.create_function(|lua, args: MultiValue| {
        let mut it = args.into_iter();
        let target = it
            .next()
            .and_then(|v| opt_inst(&v))
            .ok_or_else(|| rt_err("fire: Instance expected"))?;
        let name = match it.next() {
            Some(Value::String(s)) => s.to_str()?.to_string(),
            _ => return Err(rt_err("fire: event name expected")),
        };
        world(lua)?.fire(target, &name, it.collect());
        Ok(())
    })?;
    let setbin = lua.create_function(|lua, (inst, key, data): (Value, String, mlua::LuaString)| {
        let r = opt_inst(&inst).ok_or_else(|| rt_err("setbin: Instance expected"))?;
        let bytes: Vec<u8> = data.as_bytes().to_vec();
        store_prop(lua, r, &key, Variant::BinaryString(bytes.into()))
    })?;
    // An animation asset already downloaded (__rs_asset_ready said true),
    // decoded into a Model: the Animator loads clips itself, on either side,
    // not through InsertService (server-only, and it yields). The decode
    // runs on the asset workers, as Roblox's clips load asynchronously
    // (an AnimationTrack's Length is 0 until its clip is in): returns
    // (nil, true) until it is done. A character's dozen clips decoded in
    // its arrival frame took hundreds of ms of one step.
    lua.globals().set(
        "__rs_anim_asset",
        lua.create_function(|lua, id: f64| {
            let _s = rustudio_core::bench::scope("anim_asset_decode");
            let id = id as u64;
            let key = id.to_string();
            let stashed = STASHED_DOMS.with(|m| m.borrow_mut().remove(&id));
            let decoded = if let Some(dom) = stashed {
                Some(Some(dom))
            } else if rustudio_core::assets::sync_decode() || rbx_dom_weak::deterministic() {
                None
            } else {
                let taken = DECODES.with(|j| {
                    let mut j = j.borrow_mut();
                    j.poll();
                    j.take(&key)
                });
                match taken {
                    Some(doc) => Some(doc),
                    None => {
                        if !DECODES.with(|j| j.borrow().running(&key)) {
                            let rustudio_core::assets::Fetch::Ready(bytes) = rustudio_core::assets::public_prefetch(id) else {
                                return Ok((Value::Nil, false));
                            };
                            DECODES.with(|j| j.borrow_mut().start(&key, move || rustudio_core::doc::Document::decode(&bytes).ok()));
                        }
                        return Ok((Value::Nil, true));
                    }
                }
            };
            let doc = match decoded {
                Some(doc) => doc,
                None => match rustudio_core::assets::public_prefetch(id) {
                    rustudio_core::assets::Fetch::Ready(bytes) => rustudio_core::doc::Document::decode(&bytes).ok(),
                    _ => None,
                },
            };
            let Some(mut tmp) = doc else {
                return Ok((Value::Nil, false));
            };
            let r = super::super::ext::create_any(lua, "Model")?;
            {
                let mut w = world(lua)?;
                for child in tmp.root().children().to_vec() {
                    tmp.transfer(child, &mut w.dm().dom, r);
                }
            }
            Ok((inst_value(lua, r)?, false))
        })?,
    )?;
    // StarterPlayer.AvatarJointUpgrade (rig.rs) and the upgraded joint
    // builder, for BuildRigFromAttachments / ReplaceBodyPartR15.
    lua.globals().set(
        "__rs_anim_joint_upgrade",
        lua.create_function(|lua, ()| Ok(crate::rig::joint_upgrade(world(lua)?.d())))?,
    )?;
    // ApplyAvatarRulesAsync's collision rules, for UsesAvatarCollider and
    // GetCanCollideOnDeath: (humanoid, made the single collider, BodyPartsCollidableOnDeath).
    lua.globals().set(
        "__rs_anim_collision_rules",
        lua.create_function(|lua, (h, single, collidable): (Value, bool, bool)| {
            let h = opt_inst(&h).ok_or_else(|| rt_err("Humanoid expected"))?;
            state(lua).collision_rules.insert(h, (single, collidable));
            Ok(())
        })?,
    )?;
    lua.globals().set(
        "__rs_anim_joint_spec",
        lua.create_function(|lua, name: String| {
            let Some(sp) = crate::rig::upgrade_spec(&name) else { return Ok(Value::Nil) };
            let t = lua.create_table()?;
            t.set("UpperAngle", sp.upper)?;
            t.set("TwistLowerAngle", sp.twist.0)?;
            t.set("TwistUpperAngle", sp.twist.1)?;
            t.set("MaxFrictionTorque", sp.friction)?;
            if let Some((r0, r1)) = sp.rotation {
                t.set("Rotation0", lua.create_sequence_from(r0)?)?;
                t.set("Rotation1", lua.create_sequence_from(r1)?)?;
            }
            Ok(Value::Table(t))
        })?,
    )?;
    let (call, props, writes): (Function, Function, Function) = lua
        .load(include_str!("anim_lib.luau"))
        .set_name("=rustudio.anim")
        .call((create, fire, setbin))?;
    lua.set_named_registry_value("rs_anim_call", call)?;
    lua.set_named_registry_value("rs_anim_props", props)?;
    lua.set_named_registry_value("rs_anim_writes", writes)?;
    Ok(())
}

/// Finds the Motors and IKControls (every 30 frames, or after a script
/// touched one). Only what changed in the DataModel since the last look is
/// visited (doc::ClassIndex), so this is cheap even when a script writes a
/// Motor every frame.
fn rescan(lua: &Lua) -> mlua::Result<()> {
    let mut index = state(lua)
        .index
        .take()
        .unwrap_or_else(|| rustudio_core::doc::ClassIndex::new(rustudio_core::doc::Reader::Anim));
    let (doc_id, tree_rev, motors, iks) = {
        let mut w = world(lua)?;
        let d = w.dm();
        let doc_id = d.id;
        let tree_rev = d.tree_revision;
        index.update(d, |c| matches!(c, "Motor" | "Motor6D" | "IKControl"));
        let mut motors = Vec::new();
        let mut iks = Vec::new();
        for r in index.list() {
            match d.dom.get_by_ref(*r).map(|i| i.class.as_str()) {
                Some("Motor" | "Motor6D") => motors.push(*r),
                Some("IKControl") => iks.push(*r),
                _ => {}
            }
        }
        let iks = anim_ik::by_priority(d, &iks);
        (doc_id, tree_rev, motors, iks)
    };
    let mut s = state(lua);
    s.index = Some(index);
    s.doc_id = doc_id;
    s.tree_rev = tree_rev;
    s.motors = motors;
    s.ik.retain(|k, _| iks.contains(k));
    s.iks = iks;
    s.dirty = false;
    s.scanned = true;
    Ok(())
}

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    if lua.app_data_ref::<AnimState>().is_none() {
        lua.set_app_data(AnimState::default());
    }
    let (doc_id, tree_rev) = {
        let w = world(lua)?;
        if w.mode == RunMode::Edit {
            return Ok(());
        }
        let d = w.d();
        (d.id, d.tree_revision)
    };
    let need = {
        let mut s = state(lua);
        s.frame += 1;
        !s.scanned || s.dirty || s.doc_id != doc_id || s.tree_rev != tree_rev
    };
    if need {
        rescan(lua)?;
    }
    step_motors(lua, dt as f32)
}

/// Motor & Motor6D (Studio 0.744 P6, `Studio`/`Studio`):
/// CurrentAngle moves to DesiredAngle at `|MaxVelocity| * dt * 60.0` around
/// local Z of `C0`, and the unanchored side follows
/// `Part0 · C0 · Rz(CurrentAngle) · C1⁻¹`. For `Motor6D`, a non-identity
/// `Transform` overrides `CurrentAngle` (P6 6c).
fn step_motors(lua: &Lua, dt: f32) -> mlua::Result<()> {
    let mut writes: Vec<(Ref, f32, Option<(Ref, rustudio_core::math::Xform)>)> = Vec::new();
    {
        let w = world(lua)?;
        // Networked clients receive stepped motor angles from the server;
        // server worlds and standalone client worlds step directly.
        if w.side != Side::Server && w.has_peer {
            return Ok(());
        }
        let Some(st) = lua.app_data_ref::<AnimState>() else { return Ok(()) };
        if st.motors.is_empty() {
            return Ok(());
        }
        let d = w.d();
        let Some(ws) = d.workspace() else { return Ok(()) };
        let k_cur = rustudio_core::ukey!("CurrentAngle");
        let k_want = rustudio_core::ukey!("DesiredAngle");
        let k_vel = rustudio_core::ukey!("MaxVelocity");
        let k_en = rustudio_core::ukey!("Enabled");
        let k_tr = rustudio_core::ukey!("Transform");
        let k_p0 = rustudio_core::ukey!("Part0");
        let k_p1 = rustudio_core::ukey!("Part1");
        let k_anch = rustudio_core::ukey!("Anchored");
        let k_cf = rustudio_core::ukey!("CFrame");
        let k_c0 = rustudio_core::ukey!("C0");
        let k_c1 = rustudio_core::ukey!("C1");
        let f_val = |v: Option<&Variant>| match v {
            Some(Variant::Float32(v)) => *v,
            Some(Variant::Float64(v)) => *v as f32,
            _ => 0.0,
        };
        let anchored = |p: Ref| {
            d.dom.get_by_ref(p).is_some_and(|i| {
                i.class == "Terrain" || matches!(i.properties.get(&k_anch), Some(Variant::Bool(true)))
            })
        };
        let cf_key = |r: Ref, k: rbx_dom_weak::Ustr| match d.dom.get_by_ref(r).and_then(|i| i.properties.get(&k)) {
            Some(Variant::CFrame(c)) => rustudio_core::math::Xform::from_cframe(c),
            _ => anim_ik::ident(),
        };
        for &m in &st.motors {
            let Some(inst) = d.dom.get_by_ref(m) else { continue };
            let cur = f_val(inst.properties.get(&k_cur));
            let want = f_val(inst.properties.get(&k_want));
            if (want - cur).abs() < 1e-7 {
                continue;
            }
            if matches!(inst.properties.get(&k_en), Some(Variant::Bool(false))) || !d.is_ancestor(ws, m) {
                continue;
            }
            if inst.class == "Motor6D" {
                if let Some(Variant::CFrame(c)) = inst.properties.get(&k_tr) {
                    let tr = rustudio_core::math::Xform::from_cframe(c);
                    if tr.pos.length_squared() > 1e-10 || !tr.rot.abs_diff_eq(Mat3::IDENTITY, 1e-5) {
                        continue;
                    }
                }
            }
            let part = |k: rbx_dom_weak::Ustr| match inst.properties.get(&k) {
                Some(Variant::Ref(p)) if p.is_some() && d.exists(*p) && d.is_ancestor(ws, *p) => Some(*p),
                _ => None,
            };
            let (Some(p0), Some(p1)) = (part(k_p0), part(k_p1)) else { continue };
            if p0 == p1 || (anchored(p0) && anchored(p1)) {
                continue;
            }
            let vel = f_val(inst.properties.get(&k_vel)).abs();
            let stepv = vel * 60.0 * dt;
            let new = cur + (want - cur).clamp(-stepv, stepv);
            let place = if !anchored(p1) {
                let rz = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_z(new) };
                let xf = anim_ik::mul(
                    &anim_ik::mul(&anim_ik::mul(&cf_key(p0, k_cf), &cf_key(m, k_c0)), &rz),
                    &cf_key(m, k_c1).inverse(),
                );
                Some((p1, xf))
            } else if !anchored(p0) {
                let rz = rustudio_core::math::Xform { pos: Vec3::ZERO, rot: Mat3::from_rotation_z(-new) };
                let xf = anim_ik::mul(
                    &anim_ik::mul(&anim_ik::mul(&cf_key(p1, k_cf), &cf_key(m, k_c1)), &rz),
                    &cf_key(m, k_c0).inverse(),
                );
                Some((p0, xf))
            } else {
                None
            };
            writes.push((m, new, place));
        }
    }
    for (m, a, place) in writes {
        store_prop(lua, m, "CurrentAngle", Variant::Float32(a))?;
        if let Some((p, xf)) = place {
            store_prop(lua, p, "CFrame", anim_ik::to_variant(&xf))?;
        }
    }
    Ok(())
}

/// Animator:ApplyJointVelocities(motors): transfers the last Animator frame's
/// joint Transform velocity onto each motor's unanchored Part1 assembly.
/// Formula measured exact to 5 decimals against Studio 0.748:
///   delta = C0 * T_curr * T_prev^-1 * C0^-1
///   v_part1 = v_part0 + R_part0 * (delta.pos / dt)
///   w_part1 = w_part0 + R_part0 * (axis_angle(delta.rot) / dt)
/// Skipped when Part1 is anchored or joined to an anchored part via an enabled joint.
fn apply_joint_velocities(lua: &Lua, arg: &Value) -> mlua::Result<()> {
    if matches!(arg, Value::Nil) {
        return Err(rt_err("Argument 1 missing or nil"));
    }
    let Value::Table(tbl) = arg else {
        return Err(rt_err("motors must be an array."));
    };
    let mut max_idx: usize = 0;
    let mut count: usize = 0;
    for pair in tbl.pairs::<Value, Value>() {
        let (k, _) = pair?;
        let idx = match k {
            Value::Integer(i) if i >= 1 => i as usize,
            Value::Number(n) if n >= 1.0 && n.fract() == 0.0 => n as usize,
            _ => return Err(rt_err("motors must be an array.")),
        };
        max_idx = max_idx.max(idx);
        count += 1;
    }
    if count != max_idx {
        return Err(rt_err("motors must be an array."));
    }
    let mut motors: Vec<Ref> = Vec::with_capacity(count);
    for i in 1..=count {
        let v: Value = tbl.raw_get(i)?;
        let Some(r) = opt_inst(&v) else {
            return Err(rt_err(format!("Value at index {i} was not an instance.")));
        };
        let is_m6d = world(lua)?.d().class_of(r).is_some_and(|c| c == "Motor6D");
        if !is_m6d {
            return Err(rt_err(format!("Value at index {i} was not a Motor6D.")));
        }
        motors.push(r);
    }
    if motors.is_empty() {
        return Ok(());
    }
    let mut updates: Vec<(Ref, Vec3, Vec3, Vec3)> = Vec::new();
    let doc_id = {
        let w = world(lua)?;
        let d = w.d();
        let doc_id = d.id;
        for m in motors {
            let Some((t_prev, t_curr, dt)) = anim_tracks::last_joint_delta(lua, m) else {
                continue;
            };
            if dt <= 1e-9 {
                continue;
            }
            let Some((p0, p1, c0, _c1)) = rustudio_core::body::joint_frames(d, m) else {
                continue;
            };
            if matches!(d.prop(p1, "Anchored"), Some(Variant::Bool(true))) {
                continue;
            }
            // If the motor itself is enabled and Part0 is anchored, Part1's assembly
            // is grounded (Studio 0.748 leaves AssemblyLinear/AngularVelocity at 0).
            let m_enabled = !matches!(d.prop(m, "Enabled"), Some(Variant::Bool(false)));
            if m_enabled && matches!(d.prop(p0, "Anchored"), Some(Variant::Bool(true))) {
                continue;
            }
            // Check if any enabled joint on p1 connects to an anchored part.
            let p1_grounded = d
                .dom
                .get_by_ref(p1)
                .map(|i| {
                    i.children().iter().any(|&c| {
                        let Some(ci) = d.dom.get_by_ref(c) else { return false };
                        if !matches!(
                            ci.class.as_str(),
                            "Motor6D" | "Weld" | "WeldConstraint" | "Motor" | "Snap" | "RigidConstraint" | "AnimationConstraint"
                        ) {
                            return false;
                        }
                        if matches!(d.prop(c, "Enabled"), Some(Variant::Bool(false))) {
                            return false;
                        }
                        if let Some((a, b)) = rustudio_core::body::joint_parts(d, c) {
                            let other = if a == p1 { b } else if b == p1 { a } else { return false };
                            matches!(d.prop(other, "Anchored"), Some(Variant::Bool(true)))
                        } else {
                            false
                        }
                    })
                })
                .unwrap_or(false);
            if p1_grounded {
                continue;
            }
            let p0_xf = match d.prop(p0, "CFrame") {
                Some(Variant::CFrame(c)) => rustudio_core::math::Xform::from_cframe(&c),
                _ => anim_ik::ident(),
            };
            let p1_pos = match d.prop(p1, "CFrame") {
                Some(Variant::CFrame(c)) => rustudio_core::math::Xform::from_cframe(&c).pos,
                _ => Vec3::ZERO,
            };
            let t_delta = anim_ik::mul(&t_curr, &t_prev.inverse());
            let delta = anim_ik::mul(&anim_ik::mul(&c0, &t_delta), &c0.inverse());
            let inv_dt = 1.0 / (dt as f32);
            let v_rel = p0_xf.rot * (delta.pos * inv_dt);
            let mut q = glam::Quat::from_mat3(&delta.rot).normalize();
            if q.w < 0.0 {
                q = -q;
            }
            let (axis, angle) = q.to_axis_angle();
            let w_rel = p0_xf.rot * (axis * (angle * inv_dt));
            let v0 = w.velocities.get(&p0).copied().unwrap_or(Vec3::ZERO);
            let w0 = rustudio_physics::physics::live::with_stats(doc_id, |s| s.spin.get(&p0).map(|x| x.0))
                .flatten()
                .unwrap_or(Vec3::ZERO);
            updates.push((p1, v0 + v_rel, w0 + w_rel, p1_pos));
        }
        doc_id
    };
    if updates.is_empty() {
        return Ok(());
    }
    let mut spins_overlay = Vec::with_capacity(updates.len());
    {
        let mut w = world(lua)?;
        for &(p1, v, ang, pos) in &updates {
            w.velocities.insert(p1, v);
            w.velocity_requests.push((p1, v));
            rustudio_physics::physics::live::queue_spin_set(doc_id, p1, ang);
            spins_overlay.push((p1, (ang, pos)));
        }
    }
    rustudio_physics::physics::live::overlay_spins(doc_id, spins_overlay);
    for (p1, v, ang, _) in updates {
        let lv = Variant::Vector3(rbx_dom_weak::types::Vector3::new(v.x, v.y, v.z));
        let av = Variant::Vector3(rbx_dom_weak::types::Vector3::new(ang.x, ang.y, ang.z));
        let _ = store_prop(lua, p1, "AssemblyLinearVelocity", lv);
        let _ = store_prop(lua, p1, "AssemblyAngularVelocity", av);
    }
    Ok(())
}

/// After the Animator's tracks: every IKControl, lowest Priority first.
fn after(lua: &Lua, dt: f32) -> mlua::Result<()> {
    let iks = state(lua).iks.clone();
    for ik in iks {
        let mut st = state(lua).ik.get(&ik).cloned().unwrap_or_default();
        let out = {
            let w = world(lua)?;
            if !w.d().exists(ik) {
                continue;
            }
            anim_ik::solve(w.d(), ik, &mut st, dt)
        };
        state(lua).ik.insert(ik, st);
        for (m, t) in out.into_iter().flatten() {
            store_prop(lua, m, "Transform", anim_ik::to_variant(&t))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rustudio_core::doc::Document;
    use crate::runtime::{RunMode, Runtime, World};
    use rbx_dom_weak::InstanceBuilder;

    /// Runs a server Script for up to `frames` frames (PreAnimation fired
    /// each one, as Play does) and checks it printed `anim-pass`.
    fn run(source: &str, frames: usize) {
        run_with(source, frames, |_| {});
    }

    fn run_with(source: &str, frames: usize, setup: impl FnOnce(&mut Document)) {
        let mut d = Document::new_place();
        setup(&mut d);
        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            parent,
            InstanceBuilder::new("Script")
                .with_name("AnimDomain")
                .with_property("Source", format!("game:GetService('RunService')\n{source}")),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let rs = {
            let w = rt.world_mut().unwrap();
            w.d().find_child(w.d().dom.root_ref(), "RunService").unwrap()
        };
        for _ in 0..frames {
            rt.fire(rs, "PreAnimation", vec![mlua::Value::Number(1.0 / 60.0)]);
            rt.step(1.0 / 60.0);
        }
        let output = rt.leave().output;
        assert!(output.iter().any(|(_, s)| s.contains("anim-pass")), "{output:?}");
    }

    /// Studio 0.750 (server Script in Play): MaxHealth = -1 and MaxHealth =
    /// 0/0 both store 0 and leave Health at 100; a later Health = 5 then
    /// reads 0. Before, a negative or NaN MaxHealth set on a rootless
    /// Humanoid panicked in f32::clamp on the next Health write or TakeDamage.
    #[test]
    fn negative_or_nan_max_health_stores_zero() {
        run(r#"
local function eq(a, b, what) assert(a == b, what .. ": " .. tostring(a) .. " ~= " .. tostring(b)) end
for _, bad in {-1, 0/0} do
    local h = Instance.new("Humanoid")
    h.MaxHealth = bad
    eq(h.MaxHealth, 0, "rootless MaxHealth")
    eq(h.Health, 100, "rootless Health")
    h:TakeDamage(1)
    local m = Instance.new("Model")
    local root = Instance.new("Part") root.Name = "HumanoidRootPart" root.Anchored = true root.Parent = m
    local r = Instance.new("Humanoid")
    r.MaxHealth = bad
    r.Parent = m
    m.Parent = workspace
    r.Health = 5
    eq(r.Health, 0, "rooted Health after MaxHealth " .. tostring(bad))
    r.MaxHealth = bad
    eq(r.MaxHealth, 0, "rooted MaxHealth")
end
print("anim-pass")
"#, 1);
    }

    /// A place file can hold MaxHealth = -1 or NaN; writing 0 to a rooted
    /// Humanoid's MaxHealth then stores 0 (the setter compares with what is
    /// stored, not with the value read as >= 0).
    #[test]
    fn max_health_zero_replaces_a_loaded_invalid_value() {
        run_with(
            r#"
for _, name in {"Negative", "NaN"} do
    local h = workspace[name].Humanoid
    h.MaxHealth = 0
    assert(h.MaxHealth == 0, name .. " MaxHealth reads " .. tostring(h.MaxHealth))
end
print("anim-pass")
"#,
            1,
            |d| {
                let ws = d.workspace().unwrap();
                for (name, bad) in [("Negative", -1.0f32), ("NaN", f32::NAN)] {
                    let m = d.dom.insert(ws, InstanceBuilder::new("Model").with_name(name));
                    d.dom.insert(
                        m,
                        InstanceBuilder::new("Part").with_name("HumanoidRootPart").with_property("Anchored", true),
                    );
                    d.dom.insert(m, InstanceBuilder::new("Humanoid").with_name("Humanoid").with_property("MaxHealth", bad));
                }
            },
        );
    }

    /// Humanoid:Clone leaves out the properties that are not saved (Jump,
    /// Sit, WalkToPoint and the like), as #147 made it; Clone itself is
    /// Instance:Clone now (runtime.rs).
    #[test]
    fn humanoid_clone_resets_unsaved_properties() {
        run(r#"
local h = Instance.new("Humanoid")
h.Jump = true
h.Sit = true
h.WalkToPoint = Vector3.new(1, 2, 3)
h.CameraOffset = Vector3.new(0, 1, 0)
local c = h:Clone()
assert(c.Jump == false and c.Sit == false, "Jump / Sit copied")
assert(c.WalkToPoint == Vector3.zero, "WalkToPoint copied: " .. tostring(c.WalkToPoint))
assert(c.CameraOffset == Vector3.zero, "CameraOffset copied")
print("anim-pass")
"#, 1);
    }

    /// A Humanoid's state machine data goes with it once the collector
    /// frees it (an NPC spawner kept every Humanoid it ever made).
    #[test]
    fn freed_humanoids_leave_no_state_machine_data() {
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().unwrap();
        rt.lua
            .load(
                r#"
for i = 1, 20 do
    local m = Instance.new("Model")
    local root = Instance.new("Part") root.Name = "HumanoidRootPart" root.Parent = m
    local h = Instance.new("Humanoid") h.Parent = m
    m.Parent = workspace
    h.Health = 50
    m:Destroy()
end
"#,
            )
            .set_name("@ServerScriptService.Script")
            .exec()
            .unwrap();
        rt.dispatch();
        let kept = |rt: &Runtime| rt.lua.app_data_ref::<super::HumStore>().map_or(0, |s| s.kept.len());
        assert_eq!(kept(&rt), 20, "the Health writes should have made state machine data");
        for _ in 0..100 {
            let _ = rt.lua.gc_collect();
            let _ = rt.lua.gc_collect();
            rt.collect(&|_| false, usize::MAX);
            if rt.world_mut().is_some_and(|w| w.orphans.is_empty()) {
                break;
            }
        }
        assert!(rt.world_mut().is_some_and(|w| w.orphans.is_empty()), "the destroyed models were not freed");
        assert_eq!(kept(&rt), 0, "freed Humanoids still have state machine data");
        rt.leave();
    }

    #[test]
    fn float_curve_keys_as_studio() {
        run(r#"
local function eq(a, b) assert(a == b, tostring(a) .. " ~= " .. tostring(b)) end
local function near(a, b) assert(math.abs(a - b) < 1e-4, tostring(a) .. " ~= " .. tostring(b)) end
local c = Instance.new("FloatCurve")
eq(c.Length, 0); eq(c:GetValueAtTime(1), nil)
local r = c:InsertKey(FloatCurveKey.new(1, 10, Enum.KeyInterpolationMode.Linear)); eq(r[1], true); eq(r[2], 0)
r = c:InsertKey(FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Linear)); eq(r[1], true); eq(r[2], 0)
r = c:InsertKey(FloatCurveKey.new(1, 20, Enum.KeyInterpolationMode.Linear)); eq(r[1], false); eq(r[2], 1)
eq(c.Length, 2); near(c:GetValueAtTime(0.5), 10); near(c:GetValueAtTime(-1), 0); near(c:GetValueAtTime(5), 20)
local i = c:GetKeyIndicesAtTime(9); eq(i[1], 1); eq(i[2], 2)
eq(select(2, pcall(c.GetKeyAtIndex, c, 0)), "FloatCurve index is out of range")
eq(c:RemoveKeyAtIndex(1, 10), 2); eq(c:RemoveKeyAtIndex(1), 0)
eq(select(2, pcall(c.RemoveKeyAtIndex, c, 0)), "Invalid argument provided: startingIndex.")
eq(c:SetKeys({FloatCurveKey.new(2, 1), FloatCurveKey.new(1, 0), FloatCurveKey.new(2, 5)}), 2)
near(c:GetValueAtTime(1.5), 0.5)
local k = FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Cubic); k.RightTangent = 1
local k2 = FloatCurveKey.new(1, 0, Enum.KeyInterpolationMode.Cubic); k2.LeftTangent = -1
c:SetKeys({k, k2}); near(c:GetValueAtTime(0.5), 0.25); near(c:GetValueAtTime(0.25), 0.1875)
eq(c:GetKeys()[1].RightTangent, 1); eq(c:GetKeys()[1].LeftTangent, nil)
c:SetKeys({FloatCurveKey.new(1,0), FloatCurveKey.new(2,0), FloatCurveKey.new(3,0)})
for _, case in {{0,1}, {1.5,1}, {2,2}, {3,2}, {4,2}} do eq(c:GetKeyIndicesAtTime(case[1])[1], case[2]) end
eq(select(2, pcall(c.SetKeys, c, {1, 2})), "Variant cast failed")
local m = Instance.new("MarkerCurve")
m:InsertMarkerAtTime(1, "A"); m:InsertMarkerAtTime(0.5, "B"); r = m:InsertMarkerAtTime(0.5, "C")
eq(r[1], false); eq(m.Length, 2); eq(m:GetMarkers()[1].Value, "C"); eq(m:GetMarkerAtIndex(2).Time, 1)
local rc = Instance.new("RotationCurve")
rc:InsertKey(RotationCurveKey.new(0, CFrame.new(), Enum.KeyInterpolationMode.Linear))
rc:InsertKey(RotationCurveKey.new(1, CFrame.Angles(0, math.pi/2, 0), Enum.KeyInterpolationMode.Linear))
near(rc:GetValueAtTime(0.5).LookVector.X, -math.sin(math.pi/4))
eq(select(2, pcall(rc.SetKeys, rc, {RotationCurveKey.new(0, CFrame.new())})), "Variant cast failed")
eq(typeof(rc:GetKeys()[1]), "RotationCurveKey"); eq(rc:GetKeys()[1].LeftTangent, 0)
local e = Instance.new("EulerRotationCurve")
local x = e:X(); eq(x.Name, "X"); eq(x.Parent, e)
x:InsertKey(FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Linear)); x:InsertKey(FloatCurveKey.new(1, 1, Enum.KeyInterpolationMode.Linear))
local a = e:GetAnglesAtTime(0.5); near(a[1], 0.5); eq(a[2], nil)
local v = Instance.new("ValueCurve"); eq(v.ValueType, "nil"); eq(#v:InsertKeyValue(0, 1), 0)
local cv = Instance.new("CompositeValueCurve"); eq(#cv:GetComponentCurves(), 0)
print("anim-pass")
"#, 1);
    }

    #[test]
    fn animator_rebinds_while_a_track_keeps_playing() {
        let probe = include_str!("../../../../tools/parity_probe/joint_offsets/rebind_motor.luau");
        run(&format!("{probe}\nprint(\"anim-pass\")"), 80);
    }

    #[test]
    fn disabled_duplicate_motor_never_steals_walk_channel() {
        run(r#"
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Torso"
local left = Instance.new("Part", model); left.Name = "Left Leg"
local right = Instance.new("Part", model); right.Name = "Right Leg"
local arm = Instance.new("Part", model); arm.Name = "Right Arm"
local function motor(part, enabled)
    local m = Instance.new("Motor6D", root)
    m.Part0 = root; m.Part1 = part; m.Enabled = enabled
    return m
end
local l, r = motor(left, true), motor(right, true)
local disabled = motor(left, false)
local shoulder = motor(arm, true)
local seq = Instance.new("KeyframeSequence"); seq.Loop = true
for _, frame in {0, 1} do
    local k = Instance.new("Keyframe", seq); k.Time = frame
    local p = Instance.new("Pose", k); p.Name = root.Name
    local a = Instance.new("Pose", p); a.Name = left.Name; a.CFrame = CFrame.new(frame, 0, 0)
    local b = Instance.new("Pose", p); b.Name = right.Name; b.CFrame = CFrame.new(-frame, 0, 0)
end
local a = Instance.new("Animation")
a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
local t = animator:LoadAnimation(a); t.Priority = Enum.AnimationPriority.Movement; t:Play(0, 1, 0)
local swing = Instance.new("KeyframeSequence")
local k = Instance.new("Keyframe", swing)
local p = Instance.new("Pose", k); p.Name = root.Name
local q = Instance.new("Pose", p); q.Name = arm.Name; q.CFrame = CFrame.new(0, 1, 0)
local action = Instance.new("Animation")
action.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(swing)
local sword = animator:LoadAnimation(action); sword.Priority = Enum.AnimationPriority.Action
for i = 1, 20 do
    if i == 11 then sword:Play(0, 1, 1) end
    local phase = (i % 5) / 5
    t.TimePosition = phase
    task.wait(0.05)
    assert(math.abs(l.Transform.X - phase) < 0.02, tostring(l.Transform))
    assert(math.abs(r.Transform.X + phase) < 0.02, tostring(r.Transform))
    assert(math.abs(disabled.Transform.X) < 0.02, tostring(disabled.Transform))
    if i >= 11 then assert(math.abs(shoulder.Transform.Y - 1) < 0.02, tostring(shoulder.Transform)) end
end
l.Enabled = false; disabled.Enabled = true; t.TimePosition = 0.75
task.wait(0.1)
assert(math.abs(disabled.Transform.X - 0.75) < 0.02, tostring(disabled.Transform))
assert(math.abs(r.Transform.X + 0.75) < 0.02, tostring(r.Transform))
print("anim-pass")
"#, 120);
    }

    #[test]
    fn replay_from_final_keyframe_is_not_stopped_by_old_playback() {
        run_with(r#"
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Root"
local limb = Instance.new("Part", model); limb.Name = "Limb"
local motor = Instance.new("Motor6D", root); motor.Part0 = root; motor.Part1 = limb
local seq = Instance.new("KeyframeSequence"); seq.Loop = false
for _, time in {0, 0.1} do
    local k = Instance.new("Keyframe", seq); k.Time = time
    if time > 0 then k.Name = "Replay" end
    local p = Instance.new("Pose", k); p.Name = root.Name
    local q = Instance.new("Pose", p); q.Name = limb.Name
end
local a = Instance.new("Animation")
a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
local t = animator:LoadAnimation(a)
local replays, stops = 0, 0
t.KeyframeReached:Connect(function(name)
    if name == "Replay" then
        replays += 1
        t:Play(0, 1, 1)
    end
end)
t.Stopped:Connect(function() stops += 1 end)
t:Play(0, 1, 1)
task.wait(0.55)
assert(replays >= 3, "replays: " .. replays)
assert(t.IsPlaying and stops == 0, "old playback stopped the new track")
print("anim-pass")
"#, 50, |d| {
            let ws = d.workspace().unwrap();
            for key in ["SignalBehavior", "SignalBehavior2"] {
                d.dom.get_by_ref_mut(ws).unwrap().properties.insert(
                    rbx_dom_weak::ustr(key),
                    rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
                );
            }
        });
    }

    #[test]
    fn curve_animation_from_script_keys_plays() {
        run(r#"
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Root"
local limb = Instance.new("Part", model); limb.Name = "Limb"
local motor = Instance.new("Motor6D", root); motor.Part0 = root; motor.Part1 = limb
local clip = Instance.new("CurveAnimation"); clip.Loop = true
local f = Instance.new("Folder", clip); f.Name = "Root"
local g = Instance.new("Folder", f); g.Name = "Limb"
local pos = Instance.new("Vector3Curve", g); pos.Name = "Position"
local x = pos:X()
x:InsertKey(FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Linear))
x:InsertKey(FloatCurveKey.new(1, 4, Enum.KeyInterpolationMode.Linear))
local rot = Instance.new("RotationCurve", g); rot.Name = "Rotation"
rot:InsertKey(RotationCurveKey.new(0, CFrame.new(), Enum.KeyInterpolationMode.Linear))
rot:InsertKey(RotationCurveKey.new(1, CFrame.Angles(0, 0, 1), Enum.KeyInterpolationMode.Linear))
assert(math.abs(clip.Length - 1) < 1e-4, clip.Length)
local a = Instance.new("Animation")
a.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local t = animator:LoadAnimation(a); t:Play(0, 1, 0); t.TimePosition = 0.25
task.wait(0.05)
assert(math.abs(motor.Transform.X - 1) < 0.02, motor.Transform.X)
assert(math.abs(motor.Transform.RightVector.Y - math.sin(0.25)) < 0.02, motor.Transform.RightVector.Y)
assert(animator:GetTrackByAnimationId(a.AnimationId) == t)
local kfs = Instance.new("KeyframeSequence"); local kf = Instance.new("Keyframe"); kfs:AddKeyframe(kf); kf.Time = 2
assert(kfs.Length == 2 and #kfs:GetKeyframes() == 1)
local p = Instance.new("Pose"); kf:AddPose(p); assert(#kf:GetPoses() == 1)
kf:RemovePose(p); assert(p.Parent == nil)
print("anim-pass")
"#, 30);
    }

    /// Studio 0.747 (a playtest, the same clip on the character's Animator):
    /// a one-keyframe KeyframeSequence (Length 0) fades in (WeightCurrent 0.542
    /// at 0.054 s, 1 by 0.3 s), its TimePosition keeps growing, it keeps
    /// playing without Stopped / Ended, Loop on or off, and holds its pose.
    #[test]
    fn one_keyframe_clip_fades_in_and_holds_its_pose() {
        run(r#"
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Root"
local limb = Instance.new("Part", model); limb.Name = "Limb"
local motor = Instance.new("Motor6D", root); motor.Part0 = root; motor.Part1 = limb
local seq = Instance.new("KeyframeSequence"); seq.Loop = false
local kf = Instance.new("Keyframe", seq); kf.Time = 0
local p = Instance.new("Pose", kf); p.Name = "Root"
local q = Instance.new("Pose", p); q.Name = "Limb"; q.CFrame = CFrame.Angles(math.rad(90), 0, 0)
local a = Instance.new("Animation")
a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
local t = animator:LoadAnimation(a)
local ended = false
t.Stopped:Connect(function() ended = true end)
t.Ended:Connect(function() ended = true end)
t:Play()
task.wait(0.5)
assert(t.Length == 0, t.Length)
assert(math.abs(t.WeightCurrent - 1) < 1e-4, t.WeightCurrent)
assert(t.TimePosition > 0.3, t.TimePosition)
assert(t.IsPlaying and not ended)
assert(math.abs(motor.Transform.LookVector.Y - 1) < 1e-3, tostring(motor.Transform))
print("anim-pass")
"#, 60);
    }

    /// A scaled Model plays its animations scaled: each pose's offset is
    /// multiplied by the Model's scale, for Motor6Ds and Bones alike
    /// (Roblox's Model Scale API: "the Animator instance will scale any
    /// joint offsets in an animation by the scale factor of the Model the
    /// rig is rooted under").
    #[test]
    fn a_scaled_model_scales_its_animation_offsets() {
        run(r#"
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Root"; root.Anchored = true
local limb = Instance.new("Part", model); limb.Name = "Limb"
local motor = Instance.new("Motor6D", root); motor.Part0 = root; motor.Part1 = limb
local bone = Instance.new("Bone", root); bone.Name = "Spine"
model:ScaleTo(0.5)
assert(model:GetScale() == 0.5)
local seq = Instance.new("KeyframeSequence")
local kf = Instance.new("Keyframe", seq); kf.Time = 0
local p = Instance.new("Pose", kf); p.Name = "Root"
local q = Instance.new("Pose", p); q.Name = "Limb"; q.CFrame = CFrame.new(2, 0, 0) * CFrame.Angles(0, math.rad(90), 0)
local b = Instance.new("Pose", p); b.Name = "Spine"; b.CFrame = CFrame.new(0, 4, 0)
local a = Instance.new("Animation")
a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
animator:LoadAnimation(a):Play(0)
task.wait(0.2)
assert(math.abs(motor.Transform.X - 1) < 1e-3, tostring(motor.Transform))
assert(math.abs(motor.Transform.LookVector.X + 1) < 1e-3, tostring(motor.Transform))
assert(math.abs(bone.Transform.Y - 2) < 1e-3, tostring(bone.Transform))
print("anim-pass")
"#, 30);
    }

    #[test]
    fn humanoid_state_api_and_statuses() {
        run(r#"
local h = Instance.new("Humanoid")
local ev = {}
h.StateEnabledChanged:Connect(function(s, on) table.insert(ev, s.Name .. tostring(on)) end)
h.StatusAdded:Connect(function() table.insert(ev, "status") end)
assert(h:AddStatus(Enum.Status.Poison) == false and h:HasStatus(Enum.Status.Poison) == false)
assert(h:AddCustomStatus("x") == false and #h:GetStatuses() == 0)
h:SetStateEnabled(Enum.HumanoidStateType.Climbing, false)
h:SetStateEnabled(Enum.HumanoidStateType.Climbing, false)
assert(h:GetStateEnabled(Enum.HumanoidStateType.Climbing) == false)
task.wait()
assert(table.concat(ev, ",") == "Climbingfalse,Climbingfalse", table.concat(ev, ","))
local d = h:GetAppliedDescription()
assert(d:IsA("HumanoidDescription") and d.Parent == nil and h:FindFirstChildOfClass("HumanoidDescription"))
assert(d ~= h:GetAppliedDescription())
local nd = Instance.new("AnimationNodeDefinition"); local pins = 0
nd.InputPinsChanged:Connect(function() pins += 1 end)
nd:AddInputPin("A"); nd:AddInputPin("B"); nd:AddInputPin("A"); nd:RemoveInputPin("Z")
task.wait()
assert(pins == 4 and table.concat(nd:GetOrderedInputPinNames(), "") == "ABA")
assert(select(2, pcall(h.PlayEmote, h, "wave")) == "No emote exists with name wave")
assert(select(2, pcall(h.ApplyAvatarRulesAsync, h, nil)) == "Argument 1 missing or nil")
assert(select(2, pcall(h.ApplyAvatarRulesAsync, h, Instance.new("AvatarRules"))) == "AvatarSettings service not found")
local motor = Instance.new("Motor"); motor:SetDesiredAngle(1); assert(motor.DesiredAngle == 1)
assert(motor.Active == false)
print("anim-pass")
"#, 5);
    }

    /// BuildRigFromAttachments with the joint upgrade on (Studio's default)
    /// makes AnimationConstraints + ball sockets that an Animator poses and
    /// whose parts / frames read from the attachments; Disabled keeps Motor6Ds.
    #[test]
    fn upgraded_joints_build_and_animate() {
        run(r#"
local function rig()
    local m = Instance.new("Model", workspace)
    local function part(name, y)
        local p = Instance.new("Part", m); p.Name = name; p.CFrame = CFrame.new(0, y, 0); return p
    end
    local hrp, torso, arm = part("HumanoidRootPart", 3), part("UpperTorso", 3), part("RightUpperArm", 3)
    local function att(p, name, pos) local a = Instance.new("Attachment", p); a.Name = name; a.Position = pos; return a end
    att(hrp, "RootRigAttachment", Vector3.new()); att(torso, "RootRigAttachment", Vector3.new())
    att(torso, "RightShoulderRigAttachment", Vector3.new(1, 0.5, 0)); att(arm, "RightShoulderRigAttachment", Vector3.new(-0.5, 0.5, 0))
    local h = Instance.new("Humanoid", m)
    Instance.new("Animator", h)
    return m, h
end
local m, h = rig()
h:BuildRigFromAttachments()
local sh = m.RightUpperArm:FindFirstChild("RightShoulder")
assert(sh and sh:IsA("AnimationConstraint"), sh and sh.ClassName)
assert(sh.IsKinematic and sh.MaxTorque == 3000)
assert(sh.Part0 == m.UpperTorso and sh.Part1 == m.RightUpperArm, tostring(sh.Part0))
assert(sh.C0.Position == Vector3.new(1, 0.5, 0))
local bs = m.RightUpperArm:FindFirstChild("RightShoulderBallSocket")
assert(bs and bs.UpperAngle == 110 and bs.TwistLowerAngle == -85 and bs.Attachment0.Name == "JointRotation")
assert(m.UpperTorso:FindFirstChild("Root") and not m.UpperTorso:FindFirstChild("RootBallSocket"))
-- an Animator poses it
local seq = Instance.new("KeyframeSequence"); seq.Loop = true
for i = 0, 1 do
    local k = Instance.new("Keyframe", seq); k.Time = i
    local p = Instance.new("Pose", k); p.Name = "UpperTorso"
    local q = Instance.new("Pose", p); q.Name = "RightUpperArm"; q.CFrame = CFrame.new(0, 2, 0)
end
local a = Instance.new("Animation")
a.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(seq)
local t = h:LoadAnimation(a); t:Play(0)
task.wait(0.1)
assert(math.abs(sh.Transform.Y - 2) < 1e-3, tostring(sh.Transform))
-- ReplaceBodyPartR15 rebuilds the upgraded joint on the new part.
h.RigType = Enum.HumanoidRigType.R15
local new = Instance.new("Part"); new.Name = "NewArm"
local att = Instance.new("Attachment", new); att.Name = "RightShoulderRigAttachment"; att.Position = Vector3.new(-0.5, 0.5, 0)
assert(h:ReplaceBodyPartR15(Enum.BodyPartR15.RightUpperArm, new) == true)
assert(new.Parent == m and not m:FindFirstChild("RightUpperArm"))
local j = new:FindFirstChild("RightShoulder")
assert(j and j:IsA("AnimationConstraint") and j.Part0 == m.UpperTorso and new:FindFirstChild("RightShoulderBallSocket"))
assert(h:ReplaceBodyPartR15(Enum.BodyPartR15.Head, Instance.new("Part")) == false)
print("anim-pass")
"#, 20);
        // StarterPlayer.AvatarJointUpgrade = Disabled keeps Motor6D rigs.
        let mut d = rustudio_core::doc::Document::new_place();
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer").unwrap();
        d.dom.get_by_ref_mut(sp).unwrap().properties.insert(
            rbx_dom_weak::ustr("AvatarJointUpgrade"),
            rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
        );
        assert!(!crate::rig::joint_upgrade(&d));
        assert!(crate::rig::joint_upgrade(&rustudio_core::doc::Document::new_place()));
    }

    /// A RotationCurve as Studio 0.746 saved it (3 keys: Y 0, 1, 2 rad at
    /// t 0, 1, 2, Linear) reads back and plays in a CurveAnimation.
    #[test]
    fn studio_saved_rotation_curve_plays() {
        let hex = "01000000030000000d0000000000000000000000000000803f00000000000000000d000000004377f53e0000000040a9603f00000000000000000d00000000a56a573f0000000040510a3f000000000000000001000000030000000000000060090000c0120000";
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        run_with(r#"
local clip = workspace.Clip
local rc = clip.Root.Limb.Rotation
local keys = rc:GetKeys()
assert(#keys == 3 and rc.Length == 3, #keys)
assert(math.abs(keys[2].Time - 1) < 1e-4 and keys[2].Interpolation == Enum.KeyInterpolationMode.Linear)
local _, y = rc:GetValueAtTime(1.5):ToOrientation()
assert(math.abs(y - 1.5) < 1e-3, y)
assert(math.abs(clip.Length - 2) < 1e-4, clip.Length)
local model = Instance.new("Model", workspace)
local animator = Instance.new("Animator", Instance.new("AnimationController", model))
local root = Instance.new("Part", model); root.Name = "Root"
local limb = Instance.new("Part", model); limb.Name = "Limb"
local motor = Instance.new("Motor6D", root); motor.Part0 = root; motor.Part1 = limb
local a = Instance.new("Animation")
a.AnimationId = game:GetService("AnimationClipProvider"):RegisterAnimationClip(clip)
local t = animator:LoadAnimation(a); t:Play(0, 1, 0); t.TimePosition = 0.5
task.wait(0.05)
local _, ty = motor.Transform:ToOrientation()
assert(math.abs(ty - 0.5) < 0.01, ty)
-- a script edit writes Studio's bytes back
rc:InsertKey(RotationCurveKey.new(3, CFrame.Angles(0, 3, 0), Enum.KeyInterpolationMode.Linear))
print("anim-pass")
"#, 10, |d| {
            let ws = d.workspace().unwrap();
            let clip = d.dom.insert(ws, InstanceBuilder::new("CurveAnimation").with_name("Clip"));
            let root = d.dom.insert(clip, InstanceBuilder::new("Folder").with_name("Root"));
            let limb = d.dom.insert(root, InstanceBuilder::new("Folder").with_name("Limb"));
            d.dom.insert(
                limb,
                InstanceBuilder::new("RotationCurve")
                    .with_name("Rotation")
                    .with_property("ValuesAndTimes", rbx_dom_weak::types::BinaryString::from(bytes)),
            );
        });
    }

    #[test]
    fn motor_steps_and_ik_reaches() {
        run(r#"
local function near(a, b, e) assert(math.abs(a - b) < (e or 0.02), tostring(a) .. " ~= " .. tostring(b)) end
local a = Instance.new("Part", workspace); a.Anchored = true; a.CFrame = CFrame.new(10, 10, 0)
local b = Instance.new("Part", workspace); b.CFrame = CFrame.new(10, 10, 3)
local m = Instance.new("Motor"); m.Part0 = a; m.Part1 = b; m.C1 = CFrame.new(0, 0, -3); m.Parent = a
m.MaxVelocity = 0.1; m.DesiredAngle = 1
assert(m.Active)
task.wait(0.1)
near(m.CurrentAngle, 0.6, 0.11)
task.wait(0.3)
near(m.CurrentAngle, 1, 1e-4)
-- A two-bone arm: shoulder at the origin, 1 + 1 long, pointing down.
local model = Instance.new("Model", workspace)
local base = Instance.new("Part", model); base.Name = "Base"; base.Anchored = true; base.CFrame = CFrame.new(0, 0, 0)
local upper = Instance.new("Part", model); upper.Name = "Upper"; upper.CFrame = CFrame.new(0, -0.5, 0)
local lower = Instance.new("Part", model); lower.Name = "Lower"; lower.CFrame = CFrame.new(0, -1.5, 0)
local hand = Instance.new("Part", model); hand.Name = "Hand"; hand.CFrame = CFrame.new(0, -2, 0)
local function joint(name, p0, p1, c0, c1)
    local j = Instance.new("Motor6D"); j.Name = name; j.Part0 = p0; j.Part1 = p1; j.C0 = c0; j.C1 = c1; j.Parent = p1; return j
end
local sh = joint("Shoulder", base, upper, CFrame.new(), CFrame.new(0, 0.5, 0))
local el = joint("Elbow", upper, lower, CFrame.new(0, -0.5, 0), CFrame.new(0, 0.5, 0))
local wr = joint("Wrist", lower, hand, CFrame.new(0, -0.5, 0), CFrame.new())
local tgt = Instance.new("Part", workspace); tgt.Anchored = true; tgt.CFrame = CFrame.new(1, -1, 0.5)
local ik = Instance.new("IKControl", model)
ik.ChainRoot = upper; ik.EndEffector = hand; ik.Target = tgt; ik.Type = Enum.IKControlType.Position; ik.SmoothTime = 0
assert(ik:GetChainCount() == 2, ik:GetChainCount())
near(ik:GetChainLength(), 2, 1e-4)
near(ik:GetNodeLocalCFrame(2).Y, -1, 1e-4)
assert(ik:GetNodeWorldCFrame(0) == CFrame.new())
task.wait(0.2)
-- Forward kinematics of the solved joints: the wrist node on the target.
local w = ik:GetNodeWorldCFrame(3).Position
near((w - tgt.Position).Magnitude, 0, 0.01)
near((ik:GetRawFinalTarget().Position - tgt.Position).Magnitude, 0, 0.01)
-- Out of reach: 0.9913 of full stretch.
tgt.CFrame = CFrame.new(0, 5, 0)
task.wait(0.3)
near(ik:GetNodeWorldCFrame(3).Position.Magnitude, 2 * 0.9913, 0.01)
print("anim-pass")
"#, 60);
    }

    #[test]
    fn play_emote_and_get_anim_track_by_id() {
        // CoreScripts (EmotesMenu/Thunks/PlayEmote.lua) invoke
        // Humanoid:PlayEmoteAndGetAnimTrackById(emoteAssetId) at RobloxScript
        // identity; verify it loads the emote Animation, invokes Animate.PlayEmote,
        // and returns (didPlay, animTrack).
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let char_ref = d.dom.insert(ws, InstanceBuilder::new("Model").with_name("Rig"));
        let hum_ref = d.dom.insert(char_ref, InstanceBuilder::new("Humanoid"));
        let _anim_ref = d.dom.insert(hum_ref, InstanceBuilder::new("Animator"));
        let animate_ref = d.dom.insert(char_ref, InstanceBuilder::new("LocalScript").with_name("Animate"));
        let _bf_ref = d.dom.insert(animate_ref, InstanceBuilder::new("BindableFunction").with_name("PlayEmote"));

        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        let test_src = r#"
local rig = workspace:WaitForChild("Rig")
local h = rig:WaitForChild("Humanoid")
local anim = h:WaitForChild("Animator")
local bf = rig:WaitForChild("Animate"):WaitForChild("PlayEmote")

local emote_seq = Instance.new("KeyframeSequence")
local emote_kf = Instance.new("Keyframe", emote_seq)
emote_kf.Time = 0
local emote_anim_id = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(emote_seq)

local orig_load = __rs_avatar_load
__rs_avatar_load = function(id)
    if id == 123456 then
        local m = Instance.new("Model")
        local a = Instance.new("Animation", m)
        a.Name = "EmoteAnim"
        a.AnimationId = emote_anim_id
        return m
    end
    return nil
end

local seen_anim
bf.OnInvoke = function(arg)
    seen_anim = arg
    if typeof(arg) == "Instance" and arg:IsA("Animation") then
        local track = anim:LoadAnimation(arg)
        track:Play()
        return true, track
    end
    return false
end

local didPlay, track = h:PlayEmoteAndGetAnimTrackById(123456)
assert(didPlay == true, "expected didPlay == true, got " .. tostring(didPlay))
assert(seen_anim and seen_anim:IsA("Animation") and seen_anim.AnimationId == emote_anim_id)
assert(track and track:IsA("AnimationTrack") and track.IsPlaying == true)

local badPlay, badTrack = h:PlayEmoteAndGetAnimTrackById(0)
assert(badPlay == false and badTrack == nil)

__rs_avatar_load = orig_load
print("emote-by-id-pass")
"#;
        // Run as a CoreScript chunk (RobloxScript identity), matching EmotesMenu.
        let f = rt
            .lua
            .load(test_src)
            .set_name("CoreGui.RobloxGui.CoreScripts/EmotesTest")
            .into_function()
            .unwrap();
        let spawn: mlua::Function = rt.lua.globals().get::<mlua::Table>("task").unwrap().get("spawn").unwrap();
        spawn.call::<()>(f).unwrap();
        for _ in 0..5 {
            rt.step(1.0 / 60.0);
        }
        let log = rt
            .world_mut()
            .unwrap()
            .output
            .iter()
            .map(|(_, s)| s.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(log.contains("emote-by-id-pass"), "output: {log}");
    }

    /// Humanoid.UsesAvatarCollider and GetCanCollideOnDeath read the death /
    /// collision state ApplyAvatarRulesAsync leaves: false and the fallback
    /// before any rules; SingleCollider sets the flag and gives body parts
    /// BodyPartsCollidableOnDeath (the root false), other parts and R6 the
    /// fallback; Default rules clear it again.
    #[test]
    fn avatar_collider_flags_follow_the_collision_rules() {
        run(r#"
local m = Instance.new("Model")
local function part(name) local p = Instance.new("Part", m); p.Name = name; return p end
local root, head, torso, tool = part("HumanoidRootPart"), part("Head"), part("UpperTorso"), part("Sword")
local h = Instance.new("Humanoid", m)
h.RigType = Enum.HumanoidRigType.R15
m.Parent = workspace
local stray = Instance.new("Part", workspace); stray.Name = "Head"
assert(h.UsesAvatarCollider == false)
assert(h:GetCanCollideOnDeath(head, true) == true and h:GetCanCollideOnDeath(head, false) == false)
assert(select(2, pcall(h.GetCanCollideOnDeath, h, nil, true)) == "GetCanCollideOnDeath must be passed a non-nil part.")
local function rules(mode, onDeath)
    local r = Instance.new("AvatarRules")
    local c = Instance.new("AvatarCollisionRules", r)
    c.CollisionMode = mode
    c.BodyPartsCollidableOnDeath = onDeath
    return r
end
h:ApplyAvatarRulesAsync(rules(Enum.AvatarSettingsCollisionMode.SingleCollider, true))
assert(h.UsesAvatarCollider == true)
assert(h:GetCanCollideOnDeath(head, false) == true and h:GetCanCollideOnDeath(torso, false) == true)
assert(h:GetCanCollideOnDeath(root, true) == false, "the root never collides on death")
assert(h:GetCanCollideOnDeath(tool, false) == false and h:GetCanCollideOnDeath(tool, true) == true)
assert(h:GetCanCollideOnDeath(m.CollisionPart, true) == true, "the collider is not a body part")
assert(h:GetCanCollideOnDeath(stray, false) == false, "not a child of the character")
h.Health = 0
assert(h.UsesAvatarCollider == true and h:GetCanCollideOnDeath(head, false) == true)
h:ApplyAvatarRulesAsync(rules(Enum.AvatarSettingsCollisionMode.SingleCollider, false))
assert(h:GetCanCollideOnDeath(head, true) == false)
-- Rules without the single collider: the flag clears; body parts are false
-- while BodyPartsCollidableOnDeath is off, the fallback when it is on.
h:ApplyAvatarRulesAsync(rules(Enum.AvatarSettingsCollisionMode.Default, false))
assert(h.UsesAvatarCollider == false and m:FindFirstChild("CollisionPart") == nil)
assert(h:GetCanCollideOnDeath(head, true) == false and h:GetCanCollideOnDeath(root, true) == false)
h:ApplyAvatarRulesAsync(rules(Enum.AvatarSettingsCollisionMode.Default, true))
assert(h:GetCanCollideOnDeath(head, true) == true and h:GetCanCollideOnDeath(head, false) == false)
-- R6: every part is the fallback.
h:ApplyAvatarRulesAsync(rules(Enum.AvatarSettingsCollisionMode.SingleCollider, true))
h.RigType = Enum.HumanoidRigType.R6
assert(h:GetCanCollideOnDeath(head, false) == false and h:GetCanCollideOnDeath(root, true) == true)
print("anim-pass")
"#, 5);
    }

    #[test]
    fn ik_control_skinned_bone_chains_and_mixed_motor_bone_chain() {
        run(
            r#"
-- 1. Pure skinned Bone chain + Attachment under Bone effector
local model = Instance.new("Model", workspace)
local mesh = Instance.new("MeshPart", model)
mesh.Anchored = true
mesh.CFrame = CFrame.new(0, 5, 0)

local upper = Instance.new("Bone", mesh)
upper.Name = "UpperArm"
upper.CFrame = CFrame.new(0, 0, 0)

local lower = Instance.new("Bone", upper)
lower.Name = "LowerArm"
lower.CFrame = CFrame.new(0, -1, 0)

local hand = Instance.new("Bone", lower)
hand.Name = "Hand"
hand.CFrame = CFrame.new(0, -1, 0)

local tip = Instance.new("Attachment", hand)
tip.Name = "Tip"
tip.CFrame = CFrame.new(0, -0.5, 0)

local tgt = Instance.new("Part", workspace)
tgt.Anchored = true
tgt.CFrame = CFrame.new(1.5, 5, 0) * CFrame.Angles(0, math.rad(45), 0)

local ik = Instance.new("IKControl", model)
ik.ChainRoot = upper
ik.EndEffector = tip
ik.Target = tgt
ik.Type = Enum.IKControlType.Transform
ik.SmoothTime = 0

assert(ik:GetChainCount() == 2, "expected 2 Bone segments, got " .. tostring(ik:GetChainCount()))
assert(math.abs(ik:GetChainLength() - 2.0) < 1e-3, "expected length 2.0, got " .. tostring(ik:GetChainLength()))

local rs = game:GetService("RunService")
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()

local dist = (tip.WorldPosition - tgt.Position).Magnitude
assert(dist < 0.05, "Bone+Attachment IKControl did not reach target: dist=" .. tostring(dist))

-- 2. Single-Bone LookAt (HeadBone)
local head = Instance.new("Bone", mesh)
head.Name = "HeadBone"
head.CFrame = CFrame.new(0, 2, 0)
local lookTgt = Instance.new("Part", workspace)
lookTgt.Anchored = true
lookTgt.CFrame = CFrame.new(5, 7, 0)
local lookIk = Instance.new("IKControl", model)
lookIk.ChainRoot = head
lookIk.EndEffector = head
lookIk.Target = lookTgt
lookIk.Type = Enum.IKControlType.LookAt
lookIk.SmoothTime = 0

rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
local wantDir = (lookTgt.Position - head.TransformedWorldCFrame.Position).Unit
local gotDir = head.TransformedWorldCFrame.LookVector
assert(wantDir:Dot(gotDir) > 0.99, "single-Bone LookAt dot=" .. tostring(wantDir:Dot(gotDir)))

-- 3. Mixed Motor6D + Bone chain
local m2 = Instance.new("Model", workspace)
local torso = Instance.new("Part", m2); torso.Name = "Torso"; torso.Anchored = true; torso.CFrame = CFrame.new(10, 5, 0)
local armPart = Instance.new("MeshPart", m2); armPart.Name = "ArmPart"; armPart.CFrame = CFrame.new(10, 4, 0)
local m6d = Instance.new("Motor6D", torso); m6d.Part0 = torso; m6d.Part1 = armPart; m6d.C0 = CFrame.new(0, -1, 0); m6d.C1 = CFrame.new()
local b1 = Instance.new("Bone", armPart); b1.Name = "Wrist"; b1.CFrame = CFrame.new(0, -1, 0)
local b2 = Instance.new("Bone", b1); b2.Name = "Finger"; b2.CFrame = CFrame.new(0, -1, 0)
local tgt2 = Instance.new("Part", workspace); tgt2.Anchored = true; tgt2.CFrame = CFrame.new(11.5, 4, 0)
local ik2 = Instance.new("IKControl", m2)
ik2.ChainRoot = armPart
ik2.EndEffector = b2
ik2.Target = tgt2
ik2.Type = Enum.IKControlType.Position
ik2.SmoothTime = 0
assert(ik2:GetChainCount() == 2, "expected mixed chain count 2, got " .. tostring(ik2:GetChainCount()))

rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert((m6d.Transform.Position == Vector3.zero) and (m6d.Transform ~= CFrame.identity or b1.Transform ~= CFrame.identity), "mixed chain should move transforms")

print("anim-pass")
"#,
            12,
        );
    }

    #[test]
    fn animator_root_motion_delta_loop_blend_and_curve() {
        run(
            r#"
local rs = game:GetService("RunService")
local rig = Instance.new("Model", workspace)
rig.Name = "RootMotionRig"
local hrp = Instance.new("Part", rig)
hrp.Name = "HumanoidRootPart"
hrp.Anchored = true
local torso = Instance.new("Part", rig)
torso.Name = "LowerTorso"
local rootJoint = Instance.new("Motor6D", torso)
rootJoint.Part0 = hrp
rootJoint.Part1 = torso
local hum = Instance.new("Humanoid", rig)
local animator = Instance.new("Animator", hum)
rig:ScaleTo(2)

-- KeyframeSequence moving HumanoidRootPart from (0,0,0) to (0,0,-6) over 1.0s (looping)
local kfs = Instance.new("KeyframeSequence")
kfs.Loop = true
local kf0 = Instance.new("Keyframe", kfs); kf0.Time = 0
local p0 = Instance.new("Pose", kf0); p0.Name = "HumanoidRootPart"; p0.Weight = 1; p0.CFrame = CFrame.new(0, 0, 0)
local kf1 = Instance.new("Keyframe", kfs); kf1.Time = 1
local p1 = Instance.new("Pose", kf1); p1.Name = "HumanoidRootPart"; p1.Weight = 1; p1.CFrame = CFrame.new(0, 0, -6)
local id = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(kfs)

local anim = Instance.new("Animation")
anim.AnimationId = id
local track = animator:LoadAnimation(anim)
track:Play(0, 1, 1)

-- Step one 1/60s frame: delta = (-6 / 60) * scale(2) = -0.2 on Z, weight = 1.0
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert(math.abs(animator.RootMotionWeight - 1.0) < 1e-4, "expected weight 1.0, got " .. tostring(animator.RootMotionWeight))
assert(math.abs(animator.RootMotion.Position.Z - (-0.2)) < 1e-3, "expected Z=-0.2, got " .. tostring(animator.RootMotion.Position))

-- Advance near end (0.995s), then wrap across 1.0s -> ~0.0117s (dt = 1/60s -> delta Z still -0.2, NO backward spike!)
track.TimePosition = 0.995
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert(math.abs(animator.RootMotion.Position.Z - (-0.2)) < 1e-3, "loop wrap Z=" .. tostring(animator.RootMotion.Position.Z))

-- Stop immediately -> resets RootMotion to Identity and RootMotionWeight to 0
track:Stop(0)
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert(animator.RootMotionWeight == 0, "expected weight 0 after stop, got " .. tostring(animator.RootMotionWeight))
assert(animator.RootMotion == CFrame.identity, "expected identity after stop")

-- CurveAnimation root motion (with 0.5 weight): X moves 0 -> 6 over 1s
-- delta X per 1/60s frame = (6 / 60) * 0.5 * scale(2) = 0.1
local ca = Instance.new("CurveAnimation")
ca.Loop = false
local rootFolder = Instance.new("Folder", ca); rootFolder.Name = "HumanoidRootPart"
local posCurve = Instance.new("Vector3Curve", rootFolder); posCurve.Name = "Position"
local xc = posCurve:X()
xc:InsertKey(FloatCurveKey.new(0, 0, Enum.KeyInterpolationMode.Linear))
xc:InsertKey(FloatCurveKey.new(1, 6, Enum.KeyInterpolationMode.Linear))
local cid = game:GetService("AnimationClipProvider"):RegisterAnimationClip(ca)
local canim = Instance.new("Animation"); canim.AnimationId = cid
local ctrack = animator:LoadAnimation(canim)
ctrack:Play(0, 0.5, 1)
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert(math.abs(animator.RootMotionWeight - 0.5) < 1e-4, "curve weight=" .. tostring(animator.RootMotionWeight))
assert(math.abs(animator.RootMotion.Position.X - 0.1) < 1e-3, "curve X=" .. tostring(animator.RootMotion.Position.X))

print("anim-pass")
"#,
            16,
        );
    }

    #[test]
    fn editable_mesh_facs_drives_face_controls_and_wrap_deformer_live_cage_edits() {
        let mut d = Document::new_place();
        let ws = d.workspace().unwrap();
        let cage_uri = "rbxtemp://rustudio/test/wrap_cage_unit";
        let mut ref_em = crate::runtime::editable::Mesh::default();
        let rv0 = ref_em.add_vertex(glam::Vec3::new(0.0, 0.0, 0.0));
        let rv1 = ref_em.add_vertex(glam::Vec3::new(1.0, 0.0, 0.0));
        let rv2 = ref_em.add_vertex(glam::Vec3::new(0.0, 1.0, 0.0));
        let rv3 = ref_em.add_vertex(glam::Vec3::new(0.0, 0.0, 1.0));
        ref_em.add_face(&[rv0, rv1, rv2]).unwrap();
        ref_em.add_face(&[rv0, rv1, rv3]).unwrap();
        let (cage_bytes, _, _) = ref_em.to_mesh_bytes();
        rustudio_core::assets::register_generated(cage_uri, cage_bytes);

        let cage_part = d.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("WrapTargetPart")
                .with_property("MeshId", rbx_dom_weak::types::Variant::String(cage_uri.into()))
                .with_property(
                    "MeshContent",
                    rbx_dom_weak::types::Variant::Content(rbx_dom_weak::types::Content::from(cage_uri.to_string())),
                ),
        );
        d.dom.insert(
            cage_part,
            InstanceBuilder::new("WrapTarget")
                .with_name("WrapTarget")
                .with_property(
                    "CageMeshContent",
                    rbx_dom_weak::types::Variant::Content(rbx_dom_weak::types::Content::from(cage_uri.to_string())),
                ),
        );

        let parent = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
        let s = d.dom.insert(
            parent,
            InstanceBuilder::new("Script").with_name("AnimDomain").with_property(
                "Source",
                r#"
local assetService = game:GetService("AssetService")
local rs = game:GetService("RunService")

-- 1. EditableMesh with FACS pose drives FaceControls -> Bone.Transform
local em = assetService:CreateEditableMesh()
local v0 = em:AddVertex(Vector3.new(0, 0, 0))
local v1 = em:AddVertex(Vector3.new(1, 0, 0))
local v2 = em:AddVertex(Vector3.new(0, 1, 0))
em:AddTriangle(v0, v1, v2)
local b = em:AddBone({ Name = "Jaw", CFrame = CFrame.new(0, 0, 0), Virtual = true })
for _, v in { v0, v1, v2 } do
    em:SetVertexBones(v, { b })
    em:SetVertexBoneWeights(v, { 1 })
end
em:SetFacsPose(Enum.FacsActionUnit.JawDrop, { b }, { CFrame.new(0, -0.5, 0) })

local mp = assetService:CreateMeshPartAsync(Content.fromObject(em))
mp.Parent = workspace
assert(mp.HasSkinnedMesh == true, "EditableMesh MeshPart should be skinned")

local bone = Instance.new("Bone", mp)
bone.Name = "Jaw"
local fc = Instance.new("FaceControls", mp)
fc.JawDrop = 1

rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
assert(math.abs(bone.Transform.Position.Y - (-0.5)) < 1e-3, "EditableMesh FACS did not drive Bone.Transform: " .. tostring(bone.Transform.Position))

-- 2. WrapDeformer live cage EditableMesh edit re-deforms shown mesh on next step
local targetPart = workspace:WaitForChild("WrapTargetPart")
local wt = targetPart:WaitForChild("WrapTarget")
local liveCage = assetService:CreateEditableMeshAsync(wt.CageMeshContent)
local verts = liveCage:GetVertices()
local wd = Instance.new("WrapDeformer", targetPart)
wd:SetCageMeshContent(Content.fromObject(liveCage))
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
liveCage:SetPosition(verts[2], Vector3.new(2, 0, 0))
rs.PreAnimation:Wait()
rs.PreAnimation:Wait()
print("anim-pass")
"#,
            ),
        );
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(d, RunMode::Run));
        rt.bind_globals().unwrap();
        rt.run_script(s);
        let rs = {
            let w = rt.world_mut().unwrap();
            w.d().find_child(w.d().dom.root_ref(), "RunService").unwrap()
        };
        let mut shown_before = None;
        for frame in 0..10 {
            rt.fire(rs, "PreAnimation", vec![mlua::Value::Number(1.0 / 60.0)]);
            rt.step(1.0 / 60.0);
            if frame == 2 {
                shown_before = crate::runtime::editable::shown_mesh(cage_part);
            }
        }
        let shown_after = crate::runtime::editable::shown_mesh(cage_part);
        let output = rt.leave().output;
        assert!(
            output.iter().any(|(_, m)| m.starts_with("anim-pass")),
            "{output:?}"
        );
        assert!(shown_before.is_some(), "WrapDeformer should install shown mesh");
        assert_ne!(shown_before, shown_after, "live cage edit must re-snapshot shown mesh");
        let after_bytes = rustudio_core::assets::generated(shown_after.as_deref().unwrap()).expect("shown mesh bytes");
        let parsed = rustudio_core::mesh::parse(&after_bytes).expect("shown mesh parses");
        let max_x = parsed.positions.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
        assert!((max_x - 2.0).abs() < 0.05, "live cage edit should stretch vertex to x=2.0, got max_x={max_x}");
    }
}
