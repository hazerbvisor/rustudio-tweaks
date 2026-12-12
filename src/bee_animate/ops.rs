//! Direct Eclipse & Mobile-Friendly editing operations operating natively on
//! `anim_editor::state::EditorState` (`AnimationData` pose & curve tracks).
//!
//! Includes:
//! - Frame-accurate `-1f` / `+1f` stepping
//! - One-click **Easing Presets** (Linear, Smooth, Snappy, Ease In, Ease Out, Bounce, Elastic, Constant)
//! - Instant **Mirror L↔R** pose flip
//! - **Breakdown Machine** (in-between pose blend with overshoot)
//! - **Retiming** (stretch/compress, shift ±Nf, reverse)
//! - **Physics Bake to Keyframes** (spring-damper + gravity secondary motion)
//! - **Pose Library** (starter + custom saved poses with Blend %)
//! - **Luau `ModuleScript` Export** (directly into `ReplicatedStorage` or clipboard)

use std::collections::{BTreeMap, BTreeSet};

use glam::{EulerRot, Mat3, Quat, Vec3};
use rustudio_core::math::Xform;
use serde::{Deserialize, Serialize};

use crate::anim_editor::constants::TICK_FREQUENCY;
use crate::anim_editor::curves;
use crate::anim_editor::history;
use crate::anim_editor::model::{
    clamp_tick, nearest_frame, EasingDirection, EasingStyle, KeyInterpolationMode, Keyframe,
    KeyframePatch, KeyframeValue, Tick, Track, TrackType,
};
use crate::anim_editor::ops;
use crate::anim_editor::state::{is_selection_empty, EditorState, PlayState};

// ============================================================================
// Frame Stepping (-1f / +1f)
// ============================================================================

#[inline]
pub fn ticks_per_frame(fps: u32) -> Tick {
    ((TICK_FREQUENCY as f64) / (fps.max(1) as f64)).round() as Tick
}

/// Steps the playhead by `delta_frames` (`-1` or `+1`) cleanly clamped to editing length.
pub fn step_frame(state: &mut EditorState, delta_frames: i32) {
    let fps = state.frame_rate.max(1) as f64;
    let cur_frame = ((state.playback.playhead as f64) * fps / (TICK_FREQUENCY as f64)).round() as i32;
    let max_tick = state
        .animation_data
        .as_ref()
        .map(|a| a.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length);
    let max_frame = ((max_tick as f64) * fps / (TICK_FREQUENCY as f64)).round() as i32;
    let next_frame = (cur_frame + delta_frames).clamp(0, max_frame.max(1));
    let next_tick = ((next_frame as f64) * (TICK_FREQUENCY as f64) / fps).round() as Tick;
    state.playback.playhead = clamp_tick(next_tick);
    state.playback.set_play_state(PlayState::Pause);
}

// ============================================================================
// Easing Presets (One-Click on Selected or Active Keyframes)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum EasingPreset {
    Linear,
    Smooth,
    Snappy,
    EaseIn,
    EaseOut,
    Bounce,
    Elastic,
    Constant,
}

impl EasingPreset {
    pub const ALL: &'static [EasingPreset] = &[
        EasingPreset::Linear,
        EasingPreset::Smooth,
        EasingPreset::Snappy,
        EasingPreset::EaseIn,
        EasingPreset::EaseOut,
        EasingPreset::Bounce,
        EasingPreset::Elastic,
        EasingPreset::Constant,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EasingPreset::Linear => "Linear",
            EasingPreset::Smooth => "Smooth (Cubic InOut)",
            EasingPreset::Snappy => "Snappy (Cubic Out)",
            EasingPreset::EaseIn => "Ease In",
            EasingPreset::EaseOut => "Ease Out",
            EasingPreset::Bounce => "Bounce",
            EasingPreset::Elastic => "Elastic",
            EasingPreset::Constant => "Hold (Constant)",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            EasingPreset::Linear => "Linear",
            EasingPreset::Smooth => "Smooth",
            EasingPreset::Snappy => "Snappy",
            EasingPreset::EaseIn => "Ease In",
            EasingPreset::EaseOut => "Ease Out",
            EasingPreset::Bounce => "Bounce",
            EasingPreset::Elastic => "Elastic",
            EasingPreset::Constant => "Hold",
        }
    }

    pub fn to_patch(self) -> KeyframePatch {
        match self {
            EasingPreset::Linear => KeyframePatch {
                easing_style: Some(Some(EasingStyle::Linear)),
                easing_direction: Some(Some(EasingDirection::InOut)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Linear)),
                ..Default::default()
            },
            EasingPreset::Smooth => KeyframePatch {
                easing_style: Some(Some(EasingStyle::CubicV2)),
                easing_direction: Some(Some(EasingDirection::InOut)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::Snappy => KeyframePatch {
                easing_style: Some(Some(EasingStyle::CubicV2)),
                easing_direction: Some(Some(EasingDirection::Out)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::EaseIn => KeyframePatch {
                easing_style: Some(Some(EasingStyle::CubicV2)),
                easing_direction: Some(Some(EasingDirection::In)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::EaseOut => KeyframePatch {
                easing_style: Some(Some(EasingStyle::Cubic)),
                easing_direction: Some(Some(EasingDirection::Out)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::Bounce => KeyframePatch {
                easing_style: Some(Some(EasingStyle::Bounce)),
                easing_direction: Some(Some(EasingDirection::Out)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::Elastic => KeyframePatch {
                easing_style: Some(Some(EasingStyle::Elastic)),
                easing_direction: Some(Some(EasingDirection::Out)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Cubic)),
                ..Default::default()
            },
            EasingPreset::Constant => KeyframePatch {
                easing_style: Some(Some(EasingStyle::Constant)),
                easing_direction: Some(Some(EasingDirection::Out)),
                interpolation_mode: Some(Some(KeyInterpolationMode::Constant)),
                ..Default::default()
            },
        }
    }
}

/// Applies an easing preset to all selected keyframes (or the active keyframes at/before
/// the playhead across all tracks if no keyframes are explicitly selected).
pub fn apply_easing_preset(state: &mut EditorState, preset: EasingPreset) -> usize {
    let patch = preset.to_patch();
    if !is_selection_empty(&state.selected_keyframes) {
        ops::set_selected_keyframe_data(state, patch);
        return 1;
    }
    let playhead = state.playback.playhead;
    let Some(data) = state.animation_data.as_ref() else {
        return 0;
    };
    let mut has_any = false;
    if let Some(root) = data.instances.get("Root") {
        for tr in root.tracks.values() {
            if !tr.data.is_empty() || !tr.components.is_empty() {
                has_any = true;
                break;
            }
        }
    }
    if !has_any {
        return 0;
    }
    history::add_waypoint(state);
    let mut updated = 0usize;
    if let Some(data) = state.animation_data.as_mut() {
        if let Some(root) = data.instances.get_mut("Root") {
            for tr in root.tracks.values_mut() {
                updated += apply_patch_near_tick(tr, playhead, &patch);
            }
        }
    }
    state.is_dirty = true;
    updated
}

fn apply_patch_near_tick(track: &mut Track, tick: Tick, patch: &KeyframePatch) -> usize {
    let mut count = 0;
    if let Some((&t, _)) = track.data.range(..=tick).next_back() {
        if let Some(kf) = track.data.get_mut(&t) {
            patch.apply(kf);
            count += 1;
        }
    }
    for child in track.components.values_mut() {
        count += apply_patch_near_tick(child, tick, patch);
    }
    count
}

// ============================================================================
// Helper: Evaluate & Write Joint CFrame on Pose OR Curve Tracks
// ============================================================================

pub fn evaluate_joint_cframe(state: &EditorState, part: &str, tick: Tick) -> Xform {
    state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
        .and_then(|i| i.tracks.get(part))
        .and_then(|tr| curves::evaluate_cframe_track(tr, tick))
        .unwrap_or(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        })
}

pub fn write_joint_cframe(state: &mut EditorState, part: &str, tick: Tick, xf: Xform) {
    let is_channel = state.is_channel_animation();
    if !is_channel {
        ops::value_changed(
            state,
            "Root",
            &[part.to_string()],
            TrackType::CFrame,
            tick,
            KeyframeValue::CFrame(xf),
            false,
        );
        return;
    }
    // Curve / Channel mode: write Position.{X,Y,Z} and Rotation (Euler or Quaternion)
    let rot_type = state
        .animation_data
        .as_ref()
        .and_then(|d| d.get_track("Root", &[part.to_string()]))
        .and_then(|t| t.get_rotation_type())
        .unwrap_or(state.settings.default_rotation_type);
    let euler_order = state
        .animation_data
        .as_ref()
        .and_then(|d| d.get_track("Root", &[part.to_string()]))
        .and_then(|t| t.get_euler_angles_order())
        .unwrap_or(state.settings.default_euler_angles_order);

    for (ax, val) in [("X", xf.pos.x), ("Y", xf.pos.y), ("Z", xf.pos.z)] {
        ops::value_changed(
            state,
            "Root",
            &[part.to_string(), "Position".to_string(), ax.to_string()],
            TrackType::Number,
            tick,
            KeyframeValue::Number(val),
            false,
        );
    }
    if rot_type == TrackType::Quaternion {
        let q = Quat::from_mat3(&xf.rot).normalize();
        ops::value_changed(
            state,
            "Root",
            &[part.to_string(), "Rotation".to_string()],
            TrackType::Quaternion,
            tick,
            KeyframeValue::Quaternion(q),
            false,
        );
    } else {
        let angles = euler_order.to_euler_angles(xf.rot);
        for (ax, val) in [("X", angles.x), ("Y", angles.y), ("Z", angles.z)] {
            ops::value_changed(
                state,
                "Root",
                &[part.to_string(), "Rotation".to_string(), ax.to_string()],
                TrackType::Angle,
                tick,
                KeyframeValue::Angle(val),
                false,
            );
        }
    }
}

// ============================================================================
// Mirror L <-> R
// ============================================================================

pub fn mirror_part_name(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("Left") {
        format!("Right{rest}")
    } else if let Some(rest) = name.strip_prefix("Right") {
        format!("Left{rest}")
    } else {
        name.to_string()
    }
}

pub fn mirror_xform_sagittal(xf: Xform) -> Xform {
    let q = Quat::from_mat3(&xf.rot).normalize();
    let (rx, ry, rz) = q.to_euler(EulerRot::XYZ);
    let mq = Quat::from_euler(EulerRot::XYZ, rx, -ry, -rz).normalize();
    Xform {
        pos: Vec3::new(-xf.pos.x, xf.pos.y, xf.pos.z),
        rot: Mat3::from_quat(mq),
    }
}

/// Mirrors the current pose at `playhead` across Left ↔ Right cleanly (works for R15, R6,
/// pose tracks, and curve tracks!).
pub fn mirror_pose_lr(state: &mut EditorState) -> usize {
    if state.animation_data.is_none() {
        return 0;
    }
    let tick = state.playback.playhead;
    let parts: Vec<String> = if !state.selected_tracks.is_empty() {
        let mut set = BTreeSet::new();
        for path in &state.selected_tracks {
            if let Some(first) = path.first() {
                set.insert(first.clone());
                set.insert(mirror_part_name(first));
            }
        }
        set.into_iter().collect()
    } else if let Some(root) = state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
    {
        let mut set = BTreeSet::new();
        for (name, tr) in &root.tracks {
            if tr.track_type != TrackType::Facs {
                set.insert(name.clone());
                set.insert(mirror_part_name(name));
            }
        }
        set.into_iter().collect()
    } else {
        return 0;
    };

    if parts.is_empty() {
        return 0;
    }
    let mut mirrored = Vec::with_capacity(parts.len());
    for p in &parts {
        let partner = mirror_part_name(p);
        let src_xf = evaluate_joint_cframe(state, &partner, tick);
        mirrored.push((p.clone(), mirror_xform_sagittal(src_xf)));
    }
    history::add_waypoint(state);
    for (part, xf) in &mirrored {
        write_joint_cframe(state, part, tick, *xf);
    }
    state.is_dirty = true;
    mirrored.len()
}

// ============================================================================
// Breakdown Machine (In-Between Blending + Overshoot!)
// ============================================================================

/// Creates or updates a breakdown pose at `playhead` blending between the previous
/// and next keyframes for selected tracks (or all tracks). Supports overshoot (`-0.25..=1.25`).
pub fn apply_breakdown(state: &mut EditorState, bias: f32) -> usize {
    let tick = state.playback.playhead;
    let Some(root) = state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
    else {
        return 0;
    };

    let parts: Vec<String> = if !state.selected_tracks.is_empty() {
        state
            .selected_tracks
            .iter()
            .filter_map(|p| p.first().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        root.tracks
            .iter()
            .filter(|(_, tr)| tr.track_type != TrackType::Facs)
            .map(|(n, _)| n.clone())
            .collect()
    };

    let mut updates = Vec::new();
    for part in parts {
        let Some(tr) = root.tracks.get(&part) else {
            continue;
        };
        let mut ticks = BTreeSet::new();
        collect_track_ticks(tr, &mut ticks);
        let prev_t = ticks.range(..tick).next_back().copied();
        let next_t = ticks.range((tick + 1)..).next().copied();
        if let (Some(t0), Some(t1)) = (prev_t, next_t) {
            let xf0 = curves::evaluate_cframe_track(tr, t0).unwrap_or(Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            });
            let xf1 = curves::evaluate_cframe_track(tr, t1).unwrap_or(Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            });
            let pos = xf0.pos + (xf1.pos - xf0.pos) * bias;
            let q0 = Quat::from_mat3(&xf0.rot).normalize();
            let q1 = Quat::from_mat3(&xf1.rot).normalize();
            // Support overshoot outside [0,1] via angle-axis extrapolation!
            let rel = (q0.inverse() * q1).normalize();
            let (axis, mut angle) = rel.to_axis_angle();
            if angle > std::f32::consts::PI {
                angle -= std::f32::consts::TAU;
            }
            let rot = if angle.abs() < 1e-5 {
                q0
            } else {
                (q0 * Quat::from_axis_angle(axis, angle * bias)).normalize()
            };
            updates.push((
                part,
                Xform {
                    pos,
                    rot: Mat3::from_quat(rot),
                },
            ));
        }
    }

    if updates.is_empty() {
        return 0;
    }
    history::add_waypoint(state);
    for (part, xf) in &updates {
        write_joint_cframe(state, part, tick, *xf);
    }
    state.is_dirty = true;
    updates.len()
}

fn collect_track_ticks(track: &Track, out: &mut BTreeSet<Tick>) {
    for &t in track.data.keys() {
        out.insert(t);
    }
    for c in track.components.values() {
        collect_track_ticks(c, out);
    }
}

// ============================================================================
// Retiming (Stretch / Shift / Reverse)
// ============================================================================

fn remap_track_ticks(track: &mut Track, f: &dyn Fn(Tick) -> Tick) -> usize {
    let mut moved = 0;
    if !track.data.is_empty() {
        let mut next = BTreeMap::new();
        for (t, kf) in std::mem::take(&mut track.data) {
            next.insert(clamp_tick(f(t)), kf);
            moved += 1;
        }
        track.data = next;
        track.keyframes = track.data.keys().copied().collect();
    }
    for c in track.components.values_mut() {
        moved += remap_track_ticks(c, f);
    }
    moved
}

pub fn retime_scale(state: &mut EditorState, factor: f32) -> usize {
    let factor = factor.clamp(0.15, 6.0);
    if (factor - 1.0).abs() < 1e-3 || state.animation_data.is_none() {
        return 0;
    }
    let fps = state.frame_rate.max(1);
    history::add_waypoint(state);
    let mut moved = 0;
    if let Some(data) = state.animation_data.as_mut() {
        let map = |t: Tick| nearest_frame(((t as f32) * factor).round() as Tick, fps);
        for inst in data.instances.values_mut() {
            for tr in inst.tracks.values_mut() {
                moved += remap_track_ticks(tr, &map);
            }
        }
        data.set_end_tick();
        state.playback.editing_length = state
            .playback
            .editing_length
            .max(data.metadata.end_tick);
    }
    state.is_dirty = true;
    moved
}

pub fn retime_shift(state: &mut EditorState, delta_frames: i32) -> usize {
    if delta_frames == 0 || state.animation_data.is_none() {
        return 0;
    }
    let fps = state.frame_rate.max(1);
    let delta_t = delta_frames * ticks_per_frame(fps);
    history::add_waypoint(state);
    let mut moved = 0;
    if let Some(data) = state.animation_data.as_mut() {
        let map = |t: Tick| nearest_frame((t + delta_t).max(0), fps);
        for inst in data.instances.values_mut() {
            for tr in inst.tracks.values_mut() {
                moved += remap_track_ticks(tr, &map);
            }
        }
        data.set_end_tick();
        state.playback.editing_length = state
            .playback
            .editing_length
            .max(data.metadata.end_tick);
    }
    state.is_dirty = true;
    moved
}

pub fn retime_reverse(state: &mut EditorState) -> usize {
    let Some(end_t) = state.animation_data.as_ref().map(|d| d.metadata.end_tick) else {
        return 0;
    };
    if end_t <= 0 {
        return 0;
    }
    let fps = state.frame_rate.max(1);
    history::add_waypoint(state);
    let mut moved = 0;
    if let Some(data) = state.animation_data.as_mut() {
        let map = |t: Tick| nearest_frame((end_t - t).max(0), fps);
        for inst in data.instances.values_mut() {
            for tr in inst.tracks.values_mut() {
                moved += remap_track_ticks(tr, &map);
            }
        }
        data.set_end_tick();
    }
    state.is_dirty = true;
    moved
}

// ============================================================================
// Physics Bake to Keyframes (Spring-Damper + Gravity Secondary Motion)
// ============================================================================

#[derive(Debug, Clone)]
pub struct PhysicsBakeConfig {
    pub gravity: f32,
    pub stiffness: f32,
    pub damping: f32,
    pub drag: f32,
    pub impulse_y: f32,
}

impl Default for PhysicsBakeConfig {
    fn default() -> Self {
        Self {
            gravity: 28.0,
            stiffness: 18.0,
            damping: 3.5,
            drag: 0.85,
            impulse_y: 0.0,
        }
    }
}

pub fn bake_physics_to_keyframes(state: &mut EditorState, cfg: &PhysicsBakeConfig) -> usize {
    if state.animation_data.is_none() {
        return 0;
    }
    let fps = state.frame_rate.max(1);
    let dt = 1.0 / (fps as f32);
    let end_tick = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length);
    let end_f = ((end_tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64))
        .round()
        .clamp(2.0, 240.0) as i32;

    let targets: Vec<String> = if !state.selected_tracks.is_empty() {
        state
            .selected_tracks
            .iter()
            .filter_map(|p| p.first().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    } else {
        let preferred = [
            "Head",
            "LeftUpperArm",
            "LeftLowerArm",
            "RightUpperArm",
            "RightLowerArm",
            "Left Arm",
            "Right Arm",
        ];
        preferred
            .iter()
            .filter(|&&n| state.rig_cache.joints_by_part.contains_key(n))
            .map(|&n| n.to_string())
            .collect()
    };
    if targets.is_empty() {
        return 0;
    }

    let mut baked: Vec<(String, Vec<(Tick, Xform)>)> = Vec::new();
    for part in &targets {
        let mut base_pos = Vec::new();
        let mut base_rot = Vec::new();
        for f in 0..=end_f {
            let t = nearest_frame(f * ticks_per_frame(fps), fps);
            let xf = evaluate_joint_cframe(state, part, t);
            let q = Quat::from_mat3(&xf.rot).normalize();
            let (rx, ry, rz) = q.to_euler(EulerRot::XYZ);
            base_pos.push(xf.pos);
            base_rot.push(Vec3::new(rx.to_degrees(), ry.to_degrees(), rz.to_degrees()));
        }
        let mut sim_rot = base_rot[0];
        let mut vel_rot = Vec3::new(cfg.impulse_y * 10.0, 0.0, 0.0);
        let mut sim_pos = base_pos[0];
        let mut vel_pos = Vec3::new(0.0, cfg.impulse_y, 0.0);
        let mut keys = Vec::new();
        for idx in 0..base_rot.len() {
            let motion_delta = if idx > 0 {
                base_rot[idx] - base_rot[idx - 1]
            } else {
                Vec3::ZERO
            };
            let sag = Vec3::new(-cfg.gravity * 0.2, 0.0, 0.0);
            let acc_r = (base_rot[idx] + sag - sim_rot) * cfg.stiffness
                - vel_rot * cfg.damping
                - motion_delta * (cfg.drag * 6.0);
            vel_rot += acc_r * dt;
            vel_rot *= (1.0 - cfg.drag * dt * 0.4).clamp(0.1, 1.0);
            sim_rot += vel_rot * dt;

            let acc_p = (base_pos[idx] - sim_pos) * cfg.stiffness - vel_pos * cfg.damping;
            vel_pos += acc_p * dt;
            sim_pos += vel_pos * dt;

            let q = Quat::from_euler(
                EulerRot::XYZ,
                sim_rot.x.to_radians(),
                sim_rot.y.to_radians(),
                sim_rot.z.to_radians(),
            )
            .normalize();
            let t = nearest_frame((idx as i32) * ticks_per_frame(fps), fps);
            keys.push((
                t,
                Xform {
                    pos: sim_pos,
                    rot: Mat3::from_quat(q),
                },
            ));
        }
        baked.push((part.clone(), keys));
    }

    history::add_waypoint(state);
    let mut written = 0;
    for (part, keys) in baked {
        for (t, xf) in keys {
            write_joint_cframe(state, &part, t, xf);
            written += 1;
        }
    }
    state.is_dirty = true;
    written
}

// ============================================================================
// Pose Library (Starter + Custom Saved Poses)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPose {
    pub name: String,
    pub builtin: bool,
    pub joints: BTreeMap<String, ([f32; 3], [f32; 3])>,
}

#[derive(Debug, Clone, Default)]
pub struct PoseLibrary {
    pub poses: Vec<SavedPose>,
}

impl PoseLibrary {
    pub fn load_with_builtins() -> Self {
        let mut poses = builtin_poses();
        for p in load_user_poses() {
            if !poses.iter().any(|x| !x.builtin && x.name == p.name) {
                poses.push(p);
            }
        }
        Self { poses }
    }

    pub fn capture(&mut self, state: &EditorState, name: String) -> usize {
        let tick = state.playback.playhead;
        let mut joints = BTreeMap::new();
        for part in state.rig_cache.joints_by_part.keys() {
            let xf = evaluate_joint_cframe(state, part, tick);
            let q = Quat::from_mat3(&xf.rot).normalize();
            let (rx, ry, rz) = q.to_euler(EulerRot::XYZ);
            joints.insert(
                part.clone(),
                (
                    xf.pos.to_array(),
                    [rx.to_degrees(), ry.to_degrees(), rz.to_degrees()],
                ),
            );
        }
        let clean = if name.trim().is_empty() {
            format!("Pose {}", self.poses.len() + 1)
        } else {
            name.trim().to_string()
        };
        let n = joints.len();
        self.poses.retain(|p| p.builtin || p.name != clean);
        self.poses.push(SavedPose {
            name: clean,
            builtin: false,
            joints,
        });
        save_user_poses(&self.poses);
        n
    }

    pub fn delete(&mut self, name: &str) {
        self.poses.retain(|p| p.builtin || p.name != name);
        save_user_poses(&self.poses);
    }
}

pub fn apply_pose_blended(state: &mut EditorState, pose: &SavedPose, blend: f32) -> usize {
    if state.animation_data.is_none() {
        return 0;
    }
    let blend = blend.clamp(0.0, 1.0);
    let tick = state.playback.playhead;
    let mut updates = Vec::new();
    for (part, &(t_pos, t_rot)) in &pose.joints {
        if !state.rig_cache.joints_by_part.contains_key(part) {
            continue;
        }
        let cur = evaluate_joint_cframe(state, part, tick);
        let q0 = Quat::from_mat3(&cur.rot).normalize();
        let q1 = Quat::from_euler(
            EulerRot::XYZ,
            t_rot[0].to_radians(),
            t_rot[1].to_radians(),
            t_rot[2].to_radians(),
        )
        .normalize();
        let xf = Xform {
            pos: cur.pos.lerp(Vec3::from_array(t_pos), blend),
            rot: Mat3::from_quat(q0.slerp(q1, blend).normalize()),
        };
        updates.push((part.clone(), xf));
    }
    if updates.is_empty() {
        return 0;
    }
    history::add_waypoint(state);
    for (part, xf) in &updates {
        write_joint_cframe(state, part, tick, *xf);
    }
    state.is_dirty = true;
    updates.len()
}

fn pose(name: &str, entries: &[(&str, [f32; 3], [f32; 3])]) -> SavedPose {
    SavedPose {
        name: name.to_string(),
        builtin: true,
        joints: entries.iter().map(|&(k, p, r)| (k.to_string(), (p, r))).collect(),
    }
}

fn builtin_poses() -> Vec<SavedPose> {
    vec![
        pose(
            "Reset / Rest",
            &[
                ("LowerTorso", [0.0; 3], [0.0; 3]),
                ("UpperTorso", [0.0; 3], [0.0; 3]),
                ("Torso", [0.0; 3], [0.0; 3]),
                ("Head", [0.0; 3], [0.0; 3]),
                ("LeftUpperArm", [0.0; 3], [0.0; 3]),
                ("LeftLowerArm", [0.0; 3], [0.0; 3]),
                ("RightUpperArm", [0.0; 3], [0.0; 3]),
                ("RightLowerArm", [0.0; 3], [0.0; 3]),
                ("LeftUpperLeg", [0.0; 3], [0.0; 3]),
                ("LeftLowerLeg", [0.0; 3], [0.0; 3]),
                ("RightUpperLeg", [0.0; 3], [0.0; 3]),
                ("RightLowerLeg", [0.0; 3], [0.0; 3]),
                ("Left Arm", [0.0; 3], [0.0; 3]),
                ("Right Arm", [0.0; 3], [0.0; 3]),
                ("Left Leg", [0.0; 3], [0.0; 3]),
                ("Right Leg", [0.0; 3], [0.0; 3]),
            ],
        ),
        pose(
            "A-Pose",
            &[
                ("LeftUpperArm", [0.0; 3], [0.0, 0.0, -35.0]),
                ("RightUpperArm", [0.0; 3], [0.0, 0.0, 35.0]),
                ("Left Arm", [0.0; 3], [0.0, 0.0, -35.0]),
                ("Right Arm", [0.0; 3], [0.0, 0.0, 35.0]),
            ],
        ),
        pose(
            "T-Pose",
            &[
                ("LeftUpperArm", [0.0; 3], [0.0, 0.0, -88.0]),
                ("RightUpperArm", [0.0; 3], [0.0, 0.0, 88.0]),
                ("Left Arm", [0.0; 3], [0.0, 0.0, -88.0]),
                ("Right Arm", [0.0; 3], [0.0, 0.0, 88.0]),
            ],
        ),
        pose(
            "Combat Guard",
            &[
                ("LowerTorso", [0.0, -0.25, 0.0], [0.0, 28.0, 0.0]),
                ("UpperTorso", [0.0; 3], [-10.0, -18.0, 0.0]),
                ("Torso", [0.0, -0.2, 0.0], [-8.0, 20.0, 0.0]),
                ("Head", [0.0; 3], [8.0, -12.0, 0.0]),
                ("LeftUpperArm", [0.0; 3], [52.0, 18.0, -14.0]),
                ("LeftLowerArm", [0.0; 3], [72.0, 0.0, 0.0]),
                ("RightUpperArm", [0.0; 3], [42.0, -24.0, 18.0]),
                ("RightLowerArm", [0.0; 3], [88.0, 0.0, 0.0]),
                ("Left Arm", [0.0; 3], [68.0, 15.0, -10.0]),
                ("Right Arm", [0.0; 3], [58.0, -20.0, 12.0]),
            ],
        ),
        pose(
            "Run Contact",
            &[
                ("LowerTorso", [0.0, -0.15, 0.0], [-10.0, -12.0, 0.0]),
                ("UpperTorso", [0.0; 3], [-14.0, 18.0, 0.0]),
                ("LeftUpperArm", [0.0; 3], [45.0, 0.0, -8.0]),
                ("RightUpperArm", [0.0; 3], [-42.0, 0.0, 8.0]),
                ("LeftUpperLeg", [0.0; 3], [-38.0, 0.0, 0.0]),
                ("RightUpperLeg", [0.0; 3], [46.0, 0.0, 0.0]),
                ("Left Arm", [0.0; 3], [48.0, 0.0, 0.0]),
                ("Right Arm", [0.0; 3], [-44.0, 0.0, 0.0]),
                ("Left Leg", [0.0; 3], [-40.0, 0.0, 0.0]),
                ("Right Leg", [0.0; 3], [42.0, 0.0, 0.0]),
            ],
        ),
        pose(
            "Jump Apex",
            &[
                ("LowerTorso", [0.0, 0.85, 0.0], [6.0, 0.0, 0.0]),
                ("LeftUpperArm", [0.0; 3], [115.0, 0.0, -24.0]),
                ("RightUpperArm", [0.0; 3], [115.0, 0.0, 24.0]),
                ("LeftUpperLeg", [0.0; 3], [52.0, 0.0, -8.0]),
                ("LeftLowerLeg", [0.0; 3], [-74.0, 0.0, 0.0]),
            ],
        ),
    ]
}

#[cfg(all(not(target_arch = "wasm32"), not(test)))]
fn poses_path() -> std::path::PathBuf {
    rustudio_core::paths::config()
        .join("rustudio")
        .join("bee_animate_poses.json")
}

fn load_user_poses() -> Vec<SavedPose> {
    #[cfg(any(target_arch = "wasm32", test))]
    {
        Vec::new()
    }
    #[cfg(all(not(target_arch = "wasm32"), not(test)))]
    {
        std::fs::read_to_string(poses_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
}

fn save_user_poses(poses: &[SavedPose]) {
    #[cfg(any(target_arch = "wasm32", test))]
    {
        let _ = poses;
    }
    #[cfg(all(not(target_arch = "wasm32"), not(test)))]
    {
        let custom: Vec<&SavedPose> = poses.iter().filter(|p| !p.builtin).collect();
        let path = poses_path();
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Ok(raw) = serde_json::to_string_pretty(&custom) {
            let _ = std::fs::write(path, raw);
        }
    }
}

// ============================================================================
// Luau ModuleScript Export (Directly from AnimationData)
// ============================================================================

// Quoted Luau literals use decimal byte escapes for arbitrary control characters.
pub(super) fn luau_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_ascii_control() => out.push_str(&format!("\\{:03}", c as u8)),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn generate_luau_modulescript(state: &EditorState) -> Result<String, String> {
    let data = state
        .animation_data
        .as_ref()
        .ok_or("Select a clip to export")?;
    let name = luau_string(&data.metadata.name);
    let fps = data.metadata.frame_rate.max(1);
    let dur = (data.metadata.end_tick as f32) / (TICK_FREQUENCY as f32);

    let mut s = String::with_capacity(2048);
    s.push_str("-- Exported by Rustudio Clip Editor+\n");
    s.push_str("local Clip = {\n");
    s.push_str(&format!("\tName = {name},\n"));
    s.push_str(&format!("\tFrameRate = {fps},\n"));
    s.push_str(&format!("\tDuration = {dur:.4},\n"));
    s.push_str(&format!("\tLooping = {},\n", data.metadata.looping));
    s.push_str("\tTracks = {\n");

    if let Some(root) = data.instances.get("Root") {
        for (part_name, tr) in &root.tracks {
            if tr.track_type == TrackType::Facs {
                continue;
            }
            let mut ticks = BTreeSet::new();
            collect_track_ticks(tr, &mut ticks);
            if ticks.is_empty() {
                continue;
            }
            let pname = luau_string(part_name);
            s.push_str(&format!("\t\t[{pname}] = {{\n"));
            for t in ticks {
                if let Some(xf) = curves::evaluate_cframe_track(tr, t) {
                    let sec = (t as f32) / (TICK_FREQUENCY as f32);
                    let q = Quat::from_mat3(&xf.rot).normalize();
                    let (rx, ry, rz) = q.to_euler(EulerRot::XYZ);
                    s.push_str(&format!(
                        "\t\t\t{{ t = {:.4}, cf = CFrame.new({:.4}, {:.4}, {:.4}) * CFrame.Angles({:.4}, {:.4}, {:.4}) }},\n",
                        sec, xf.pos.x, xf.pos.y, xf.pos.z, rx, ry, rz
                    ));
                }
            }
            s.push_str("\t\t},\n");
        }
    }
    s.push_str("\t},\n}\n\n");
    s.push_str(
        r#"function Clip.Sample(t: number): { [string]: CFrame }
	local out = {}
	for jointName, keys in pairs(Clip.Tracks) do
		if #keys == 1 then
			out[jointName] = keys[1].cf
		elseif #keys > 1 then
			local a, b = keys[1], keys[#keys]
			for i = 1, #keys - 1 do
				if t >= keys[i].t and t <= keys[i + 1].t then
					a, b = keys[i], keys[i + 1]
					break
				end
			end
			local alpha = math.clamp((t - a.t) / math.max(b.t - a.t, 1e-5), 0, 1)
			out[jointName] = a.cf:Lerp(b.cf, alpha)
		end
	end
	return out
end

Clip.Markers = {}
Clip.Fragments = {}
"#,
    );
    // Emit one function per name. The preview enable switch is session-only.
    for (name, source) in clip_fragments(state) {
        let quoted = luau_string(name);
        mlua::chunk::Compiler::new()
            .compile(source)
            .map_err(|e| format!("Invalid fragment {name:?}: {e}"))?;
        s.push_str(&format!("\nClip.Markers[{quoted}] = {{\n"));
        for (&tick, markers) in &data.events.data {
            if let Some(value) = markers.get(name) {
                let seconds = tick as f64 / TICK_FREQUENCY as f64;
                let parameter = luau_string(value);
                s.push_str(&format!(
                    "    {{ seconds = {seconds}, parameter = {parameter} }},\n"
                ));
            }
        }
        s.push_str("}\n");
        s.push_str(&format!("Clip.Fragments[{quoted}] = function(rig, name, parameter, frame, seconds, reverse, scrub, testing, track, ...)\n"));
        // Do not reindent user code: whitespace inside multiline literals matters.
        s.push_str(source);
        s.push_str("\nend\n");
    }
    s.push('\n');
    s.push_str(include_str!("clip_runtime.luau"));
    mlua::chunk::Compiler::new()
        .compile(&s)
        .map_err(|e| format!("Could not compile clip module: {e}"))?;
    Ok(s)
}

pub(super) fn clip_fragments(state: &EditorState) -> impl Iterator<Item = (&str, &str)> {
    state
        .event_preview
        .iter()
        .flat_map(|p| p.settings.scripts.iter())
        .filter_map(|(name, f)| {
            let clip = state.animation_data.as_ref()?;
            (!f.source.trim().is_empty()
                && clip.events.data.values().any(|row| row.contains_key(name)))
            .then_some((name.as_str(), f.source.as_str()))
        })
}

#[allow(dead_code)]
fn _keep_keyframe_import() {
    let _ = Keyframe::new_pose;
}
