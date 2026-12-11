//! Physics character controllers (`ControllerManager`, `GroundController`,
//! `AirController`, `SwimController`, `ClimbController`) and sensor data types
//! (`ControllerPartSensor`, `BuoyancySensor`).
//!
//! Pure math in, force/torque/impulse out — no DOM or Lua dependencies so the
//! physics worker thread can step controllers at 240 Hz without `&Document`.

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::math::Xform;

use crate::physics::live::SensorOut;

#[derive(Debug, Clone, Copy)]
pub struct GroundCfg {
    pub ground_offset: f32,
    pub acceleration_time: f32,
    pub deceleration_time: f32,
    pub balance_max_torque: f32,
    pub balance_speed: f32,
    pub friction: f32,
    pub friction_weight: f32,
    pub move_speed_factor: f32,
    pub turn_speed_factor: f32,
    pub stand_force: f32,
    pub stand_speed: f32,
    pub rigidity_enabled: bool,
    pub balance_rigidity_enabled: bool,
}

impl Default for GroundCfg {
    fn default() -> Self {
        Self {
            ground_offset: 2.0,
            acceleration_time: 0.0,
            deceleration_time: 0.0,
            balance_max_torque: 10_000.0,
            balance_speed: 100.0,
            friction: 2.0,
            friction_weight: 1.0,
            move_speed_factor: 1.0,
            turn_speed_factor: 1.0,
            stand_force: 10_000.0,
            stand_speed: 100.0,
            rigidity_enabled: false,
            balance_rigidity_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AirCfg {
    pub balance_max_torque: f32,
    pub balance_speed: f32,
    pub linear_impulse: Vec3,
    pub vector_force: Vec3,
    pub maintain_angular_momentum: bool,
    pub maintain_linear_momentum: bool,
    pub move_max_force: f32,
    pub turn_max_torque: f32,
    pub move_speed_factor: f32,
    pub turn_speed_factor: f32,
    pub rigidity_enabled: bool,
    pub balance_rigidity_enabled: bool,
}

impl Default for AirCfg {
    fn default() -> Self {
        Self {
            balance_max_torque: 10_000.0,
            balance_speed: 100.0,
            linear_impulse: Vec3::ZERO,
            vector_force: Vec3::ZERO,
            maintain_angular_momentum: true,
            maintain_linear_momentum: true,
            move_max_force: 1_000.0,
            turn_max_torque: 10_000.0,
            move_speed_factor: 1.0,
            turn_speed_factor: 1.0,
            rigidity_enabled: false,
            balance_rigidity_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SwimCfg {
    pub acceleration_time: f32,
    pub move_speed_factor: f32,
    pub turn_speed_factor: f32,
    pub pitch_max_torque: f32,
    pub pitch_speed_factor: f32,
    pub roll_max_torque: f32,
    pub roll_speed_factor: f32,
    pub rigidity_enabled: bool,
}

impl Default for SwimCfg {
    fn default() -> Self {
        Self {
            acceleration_time: 0.0,
            move_speed_factor: 1.0,
            turn_speed_factor: 1.0,
            pitch_max_torque: 10_000.0,
            pitch_speed_factor: 1.0,
            roll_max_torque: 10_000.0,
            roll_speed_factor: 1.0,
            rigidity_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ClimbCfg {
    pub acceleration_time: f32,
    pub balance_max_torque: f32,
    pub balance_speed: f32,
    pub move_max_force: f32,
    pub move_speed_factor: f32,
    pub turn_speed_factor: f32,
    pub rigidity_enabled: bool,
}

impl Default for ClimbCfg {
    fn default() -> Self {
        Self {
            acceleration_time: 0.0,
            balance_max_torque: 10_000.0,
            balance_speed: 100.0,
            move_max_force: 10_000.0,
            move_speed_factor: 1.0,
            turn_speed_factor: 1.0,
            rigidity_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ActiveKind {
    Ground(GroundCfg),
    Air(AirCfg),
    Swim(SwimCfg),
    Climb(ClimbCfg),
}

#[derive(Debug, Clone)]
pub struct ManagerCfg {
    pub inst: Ref,
    pub root_part: Ref,
    pub active_controller: Ref,
    pub ground_sensor: Option<Ref>,
    pub climb_sensor: Option<Ref>,
    pub base_move_speed: f32,
    pub base_turn_speed: f32,
    pub moving_direction: Vec3,
    pub facing_direction: Vec3,
    pub up_direction: Vec3,
    pub kind: ActiveKind,
    pub impulse_applied: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum SensorKind {
    /// `ControllerPartSensor` (`SensorMode`: Floor = 0, Ladder = 1).
    Part { search_distance: f32, ladder: bool },
    /// `BuoyancySensor`.
    Buoyancy,
}

#[derive(Debug, Clone)]
pub struct SensorCfg {
    pub inst: Ref,
    pub host_part: Ref,
    pub part_size: Vec3,
    pub up_direction: Vec3,
    pub kind: SensorKind,
    pub collision_group: String,
    pub exclude_parts: Vec<Ref>,
    /// `Enum.SensorUpdateType.Manual` (1): preserve script-written results instead of auto-casting.
    pub manual: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SensorHit {
    pub sensed_part: Option<Ref>,
    pub hit_frame: Xform,
    pub hit_normal: Vec3,
    pub floor_vel: Vec3,
    pub floor_friction: f32,
    pub floor_friction_weight: f32,
    pub floor_dynamic: bool,
    pub floor_material: u32,
}

impl Default for SensorHit {
    fn default() -> Self {
        Self {
            sensed_part: None,
            hit_frame: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            hit_normal: Vec3::ZERO,
            floor_vel: Vec3::ZERO,
            floor_friction: 0.3,
            floor_friction_weight: 1.0,
            floor_dynamic: false,
            floor_material: rustudio_core::mech::MATERIAL_AIR,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SensorRuntime {
    Part(SensorHit),
    Buoyancy { touching_surface: bool, fully_submerged: bool },
}

impl SensorRuntime {
    pub fn to_live(&self) -> SensorOut {
        match *self {
            SensorRuntime::Part(h) => SensorOut::Part {
                sensed_part: h.sensed_part,
                hit_frame: h.hit_frame,
                hit_normal: h.hit_normal,
            },
            SensorRuntime::Buoyancy { touching_surface, fully_submerged } => SensorOut::Buoyancy {
                touching_surface,
                fully_submerged,
            },
        }
    }

    pub fn as_part(&self) -> Option<&SensorHit> {
        match self {
            SensorRuntime::Part(h) => Some(h),
            SensorRuntime::Buoyancy { .. } => None,
        }
    }
}

/// Snapshot of the controlled root body's kinematics and inertia.
#[derive(Debug, Clone, Copy)]
pub struct BodyIn {
    pub pos: Vec3,
    pub rot: Mat3,
    pub v: Vec3,
    pub w: Vec3,
    pub mass: f32,
    pub inertia: Mat3,
    pub gravity: f32,
    /// Whether the root body is in/touching water (from BuoyancySensor or terrain water).
    pub submerged: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ControllerForce {
    pub force: Vec3,
    pub torque: Vec3,
    /// Immediate linear velocity delta (from one-shot `AirController.LinearImpulse`).
    pub dv: Vec3,
    /// Opposite reaction force on a dynamic floor part `(force, world_point)`.
    pub floor_reaction: Option<(Vec3, Vec3)>,
}

/// Builds a right-handed `HitFrame` at `hit_pos` whose `+Y` (`UpVector`) aligns
/// with `normal` while keeping the sensor part's forward heading as closely as possible.
pub fn hit_frame_from_normal(hit_pos: Vec3, normal: Vec3, part_rot: Mat3) -> Xform {
    let up = normal.normalize_or(Vec3::Y);
    let fwd_hint = -part_rot.z_axis;
    let mut right = fwd_hint.cross(up);
    if right.length_squared() < 1e-6 {
        right = part_rot.x_axis - up * part_rot.x_axis.dot(up);
    }
    if right.length_squared() < 1e-6 {
        right = up.any_orthonormal_vector();
    }
    let right = right.normalize();
    let back = right.cross(up).normalize_or(Vec3::Z);
    Xform { pos: hit_pos, rot: Mat3::from_cols(right, up, back) }
}

/// Implicit critically damped upright balancing torque (removes tilt away from
/// `target_up` without fighting yaw rotation around `target_up`).
fn balance_torque(
    cur_up: Vec3,
    target_up: Vec3,
    w: Vec3,
    inertia: Mat3,
    max_torque: f32,
    speed: f32,
    rigid: bool,
    dt: f32,
) -> Vec3 {
    if max_torque <= 0.0 || dt <= 1e-6 {
        return Vec3::ZERO;
    }
    let cross = cur_up.cross(target_up);
    let sin_a = cross.length();
    let cos_a = cur_up.dot(target_up).clamp(-1.0, 1.0);
    let theta = if sin_a > 1e-5 {
        (cross / sin_a) * sin_a.atan2(cos_a)
    } else if cos_a < 0.0 {
        cur_up.any_orthonormal_vector() * std::f32::consts::PI
    } else {
        Vec3::ZERO
    };
    let w_tilt = w - target_up * w.dot(target_up);
    let w_new = if rigid {
        theta * (0.65 / dt)
    } else {
        let k = (speed.max(1.0) * 0.35).clamp(4.0, 45.0);
        let denom = 1.0 + 2.0 * dt * k + dt * dt * k * k;
        ((w_tilt + dt * k * k * theta) / denom).clamp_length_max(speed.max(1.0))
    };
    let mut tau = inertia * ((w_new - w_tilt) / dt);
    tau -= target_up * tau.dot(target_up);
    tau.clamp_length_max(max_torque)
}

/// Yaw torque turning `-body.rot.z_axis` toward `facing_dir` about `up`.
#[allow(clippy::too_many_arguments)]
fn yaw_torque(
    cur_fwd: Vec3,
    facing_dir: Vec3,
    up: Vec3,
    w: Vec3,
    inertia: Mat3,
    max_turn_speed: f32,
    max_torque: f32,
    maintain_ang: bool,
    dt: f32,
) -> Vec3 {
    if max_torque <= 0.0 || dt <= 1e-6 {
        return Vec3::ZERO;
    }
    let w_yaw = w.dot(up);
    let face_p = facing_dir - up * facing_dir.dot(up);
    let Some(face_u) = face_p.try_normalize() else {
        if maintain_ang {
            return Vec3::ZERO;
        }
        return (inertia * (up * (-w_yaw / dt))).clamp_length_max(max_torque);
    };
    let Some(cur_u) = (cur_fwd - up * cur_fwd.dot(up)).try_normalize() else {
        return Vec3::ZERO;
    };
    let sin_err = cur_u.cross(face_u).dot(up);
    let cos_err = cur_u.dot(face_u).clamp(-1.0, 1.0);
    let err = sin_err.atan2(cos_err);
    let settle_t = (dt * 4.0).max(1.0 / 30.0);
    let w_goal = (err / settle_t).clamp(-max_turn_speed, max_turn_speed);
    let dw = w_goal - w_yaw;
    (inertia * (up * (dw / dt))).clamp_length_max(max_torque)
}

/// Computes the world-space force, torque, and optional one-shot velocity delta
/// for one `ControllerManager` tick of length `dt`.
pub fn compute_force(
    mgr: &ManagerCfg,
    body: &BodyIn,
    ground: Option<&SensorHit>,
    climb: Option<&SensorHit>,
    dt: f32,
) -> ControllerForce {
    if !(body.mass > 1e-6 && body.mass.is_finite() && dt > 1e-6) {
        return ControllerForce::default();
    }
    let up = mgr.up_direction.normalize_or(Vec3::Y);
    let cur_up = body.rot.y_axis.normalize_or(Vec3::Y);
    let cur_fwd = (-body.rot.z_axis).normalize_or(Vec3::NEG_Z);
    let mut out = ControllerForce::default();

    match mgr.kind {
        ActiveKind::Ground(cfg) => {
            let max_turn = (mgr.base_turn_speed * cfg.turn_speed_factor).abs();
            let turn_torque = cfg.balance_max_torque.max(10_000.0);
            out.torque = balance_torque(
                cur_up,
                up,
                body.w,
                body.inertia,
                cfg.balance_max_torque,
                cfg.balance_speed,
                cfg.balance_rigidity_enabled,
                dt,
            ) + yaw_torque(cur_fwd, mgr.facing_direction, up, body.w, body.inertia, max_turn, turn_torque, false, dt);

            if let Some(hit) = ground.filter(|h| h.sensed_part.is_some()) {
                // 1. Vertical stand / hover spring at GroundOffset above hit point.
                let target_h = hit.hit_frame.pos.dot(up) + cfg.ground_offset;
                let cur_h = body.pos.dot(up);
                let err_h = target_h - cur_h;
                let v_rel = body.v - hit.floor_vel;
                let v_rel_y = v_rel.dot(up);
                let k_y = if cfg.rigidity_enabled {
                    38.0
                } else {
                    (cfg.stand_speed.max(1.0) * 0.28).clamp(8.0, 38.0)
                };
                let denom = 1.0 + 2.0 * dt * k_y + dt * dt * k_y * k_y;
                let v_new_y = (v_rel_y + dt * k_y * k_y * err_h) / denom;
                let a_y = (v_new_y - v_rel_y) / dt + body.gravity * up.dot(Vec3::Y);
                let f_up_mag = (body.mass * a_y).clamp(-cfg.stand_force.abs(), cfg.stand_force.abs());
                let f_up = up * f_up_mag;

                // 2. Planar locomotion along MovingDirection at BaseMoveSpeed * MoveSpeedFactor.
                let move_flat = (mgr.moving_direction - up * mgr.moving_direction.dot(up)).clamp_length_max(1.0);
                let target_speed = (mgr.base_move_speed * cfg.move_speed_factor).max(0.0);
                let v_goal = move_flat * target_speed;
                let v_rel_flat = v_rel - up * v_rel_y;
                let dv_flat = v_goal - v_rel_flat;

                let w_sum = (cfg.friction_weight + hit.floor_friction_weight).max(1e-4);
                let mu = ((cfg.friction * cfg.friction_weight + hit.floor_friction * hit.floor_friction_weight) / w_sum)
                    .max(0.0);
                let f_fric = if cfg.rigidity_enabled {
                    f32::INFINITY
                } else {
                    body.mass * body.gravity.max(1.0) * mu
                };
                let a_time = if v_goal.length_squared() > 1e-4 {
                    cfg.acceleration_time
                } else {
                    cfg.deceleration_time
                };
                let f_accel = if a_time > 1e-4 && !cfg.rigidity_enabled {
                    body.mass * (target_speed.max(1.0) / a_time)
                } else {
                    f32::INFINITY
                };
                let f_cap = f_fric.min(f_accel).min(1e7);
                let f_planar = (body.mass * dv_flat / dt).clamp_length_max(f_cap);

                out.force = f_up + f_planar;
                if hit.floor_dynamic {
                    out.floor_reaction = Some((-out.force, hit.hit_frame.pos));
                }
            }
        }
        ActiveKind::Air(cfg) => {
            let max_turn = (mgr.base_turn_speed * cfg.turn_speed_factor).abs();
            out.torque = balance_torque(
                cur_up,
                up,
                body.w,
                body.inertia,
                cfg.balance_max_torque,
                cfg.balance_speed,
                cfg.balance_rigidity_enabled,
                dt,
            ) + yaw_torque(
                cur_fwd,
                mgr.facing_direction,
                up,
                body.w,
                body.inertia,
                max_turn,
                cfg.turn_max_torque,
                cfg.maintain_angular_momentum,
                dt,
            );

            let move_flat = (mgr.moving_direction - up * mgr.moving_direction.dot(up)).clamp_length_max(1.0);
            let target_speed = (mgr.base_move_speed * cfg.move_speed_factor).max(0.0);
            let mut f = cfg.vector_force;
            if move_flat.length_squared() > 1e-5 || !cfg.maintain_linear_momentum {
                let v_flat = body.v - up * body.v.dot(up);
                let v_goal = if cfg.maintain_linear_momentum {
                    let move_mag = move_flat.length();
                    let move_u = move_flat / move_mag;
                    let v_along = v_flat.dot(move_u);
                    let desired_along = (move_mag * target_speed).max(v_along);
                    move_u * desired_along
                } else {
                    move_flat * target_speed
                };
                let dv = v_goal - v_flat;
                let cap = if cfg.rigidity_enabled { 1e7 } else { cfg.move_max_force.max(0.0) };
                f += (body.mass * dv / dt).clamp_length_max(cap);
            }
            out.force = f;

            if !mgr.impulse_applied && cfg.linear_impulse.length_squared() > 1e-8 {
                out.dv = cfg.linear_impulse / body.mass;
            }
        }
        ActiveKind::Swim(cfg) => {
            if body.submerged {
                let target_speed = (mgr.base_move_speed * cfg.move_speed_factor).max(0.0);
                let move_3d = mgr.moving_direction.clamp_length_max(1.0);
                let dv = move_3d * target_speed - body.v;
                let a_cap = if cfg.acceleration_time > 1e-4 && !cfg.rigidity_enabled {
                    target_speed.max(1.0) / cfg.acceleration_time
                } else {
                    200.0
                };
                let f_propel = (body.mass * dv / dt).clamp_length_max(body.mass * a_cap);
                out.force = f_propel + Vec3::Y * (body.mass * body.gravity);

                // Decompose upright tilt into local pitch (about X) and roll (about Z)
                // so PitchMaxTorque/PitchSpeedFactor and RollMaxTorque/RollSpeedFactor act independently.
                let cross = cur_up.cross(up);
                let sin_a = cross.length();
                let cos_a = cur_up.dot(up).clamp(-1.0, 1.0);
                let theta = if sin_a > 1e-5 {
                    (cross / sin_a) * sin_a.atan2(cos_a)
                } else if cos_a < 0.0 {
                    cur_up.any_orthonormal_vector() * std::f32::consts::PI
                } else {
                    Vec3::ZERO
                };
                let axis_torque = |axis: Vec3, max_t: f32, speed_fac: f32| -> Vec3 {
                    if max_t <= 0.0 {
                        return Vec3::ZERO;
                    }
                    let ax = axis.normalize_or(Vec3::X);
                    let ang = theta.dot(ax);
                    let w_ax = body.w.dot(ax);
                    let spd = (100.0 * speed_fac.abs()).max(1.0);
                    let w_new = if cfg.rigidity_enabled {
                        ang * (0.65 / dt)
                    } else {
                        let k = (spd * 0.35).clamp(4.0, 45.0);
                        let denom = 1.0 + 2.0 * dt * k + dt * dt * k * k;
                        ((w_ax + dt * k * k * ang) / denom).clamp(-spd, spd)
                    };
                    let t_mag = (body.inertia * (ax * ((w_new - w_ax) / dt))).dot(ax).clamp(-max_t, max_t);
                    ax * t_mag
                };
                let pitch_t = axis_torque(body.rot.x_axis, cfg.pitch_max_torque, cfg.pitch_speed_factor);
                let roll_t = axis_torque(body.rot.z_axis, cfg.roll_max_torque, cfg.roll_speed_factor);
                let max_turn = (mgr.base_turn_speed * cfg.turn_speed_factor).abs();
                let yaw_cap = cfg.pitch_max_torque.max(cfg.roll_max_torque).max(10_000.0);
                out.torque = pitch_t + roll_t + yaw_torque(cur_fwd, mgr.facing_direction, up, body.w, body.inertia, max_turn, yaw_cap, false, dt);
            }
        }
        ActiveKind::Climb(cfg) => {
            let max_turn = (mgr.base_turn_speed * cfg.turn_speed_factor).abs();
            let face_goal = if mgr.facing_direction.length_squared() > 1e-6 {
                mgr.facing_direction
            } else {
                climb
                    .filter(|h| h.sensed_part.is_some())
                    .map(|h| -h.hit_normal)
                    .unwrap_or(Vec3::NEG_Z)
            };
            out.torque = balance_torque(
                cur_up,
                up,
                body.w,
                body.inertia,
                cfg.balance_max_torque,
                cfg.balance_speed,
                cfg.rigidity_enabled,
                dt,
            ) + yaw_torque(cur_fwd, face_goal, up, body.w, body.inertia, max_turn, cfg.balance_max_torque.max(10_000.0), false, dt);

            if let Some(hit) = climb.filter(|h| h.sensed_part.is_some()) {
                let target_speed = (mgr.base_move_speed * cfg.move_speed_factor).max(0.0);
                let n = hit.hit_normal.normalize_or(Vec3::Z);
                let lateral_axis = up.cross(n).normalize_or(Vec3::X);
                let v_up_in = mgr.moving_direction.dot(up);
                let climb_in = if v_up_in.abs() > 0.05 { v_up_in } else { -mgr.moving_direction.dot(n) }.clamp(-1.0, 1.0);
                let lat_in = mgr.moving_direction.dot(lateral_axis).clamp(-1.0, 1.0);
                let v_goal = up * (climb_in * target_speed) + lateral_axis * (lat_in * target_speed * 0.5);
                let dv = v_goal - (body.v - hit.floor_vel);
                let a_cap = if cfg.acceleration_time > 1e-4 && !cfg.rigidity_enabled {
                    target_speed.max(1.0) / cfg.acceleration_time
                } else {
                    250.0
                };
                let f_cap = cfg.move_max_force.max(0.0).min(body.mass * a_cap);
                let f_climb = (body.mass * dv / dt).clamp_length_max(f_cap);
                out.force = f_climb + Vec3::Y * (body.mass * body.gravity);
            }
        }
    }

    if !out.force.is_finite() {
        out.force = Vec3::ZERO;
    }
    if !out.torque.is_finite() {
        out.torque = Vec3::ZERO;
    }
    if !out.dv.is_finite() {
        out.dv = Vec3::ZERO;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_body(pos: Vec3, rot: Mat3, v: Vec3, w: Vec3) -> BodyIn {
        BodyIn {
            pos,
            rot,
            v,
            w,
            mass: 10.0,
            inertia: Mat3::from_diagonal(Vec3::splat(5.0)),
            gravity: 196.2,
            submerged: false,
        }
    }

    fn ground_mgr(move_dir: Vec3, face_dir: Vec3) -> ManagerCfg {
        ManagerCfg {
            inst: Ref::new(),
            root_part: Ref::new(),
            active_controller: Ref::new(),
            ground_sensor: None,
            climb_sensor: None,
            base_move_speed: 16.0,
            base_turn_speed: 8.0,
            moving_direction: move_dir,
            facing_direction: face_dir,
            up_direction: Vec3::Y,
            kind: ActiveKind::Ground(GroundCfg::default()),
            impulse_applied: false,
        }
    }

    #[test]
    fn ground_controller_stands_at_ground_offset_and_upright() {
        let dt = 1.0 / 240.0;
        let hit = SensorHit {
            sensed_part: Some(Ref::new()),
            hit_frame: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            hit_normal: Vec3::Y,
            ..Default::default()
        };
        let mgr = ground_mgr(Vec3::ZERO, Vec3::NEG_Z);
        let mut body = test_body(Vec3::new(0.0, 1.4, 0.0), Mat3::from_rotation_x(0.35), Vec3::ZERO, Vec3::ZERO);
        for _ in 0..480 {
            let cf = compute_force(&mgr, &body, Some(&hit), None, dt);
            body.v += (cf.force / body.mass + Vec3::new(0.0, -body.gravity, 0.0)) * dt;
            body.pos += body.v * dt;
            let alpha = body.inertia.inverse() * cf.torque;
            body.w += alpha * dt;
            body.rot = Mat3::from_quat((glam::Quat::from_scaled_axis(body.w * dt) * glam::Quat::from_mat3(&body.rot)).normalize());
        }
        assert!((body.pos.y - 2.0).abs() < 0.05, "expected y≈2.0, got {}", body.pos.y);
        assert!(body.rot.y_axis.y > 0.99, "expected upright, got up={:?}", body.rot.y_axis);
    }

    #[test]
    fn ground_controller_moves_and_faces_direction() {
        let dt = 1.0 / 240.0;
        let hit = SensorHit {
            sensed_part: Some(Ref::new()),
            hit_frame: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            hit_normal: Vec3::Y,
            ..Default::default()
        };
        let mgr = ground_mgr(Vec3::X, Vec3::X);
        let mut body = test_body(Vec3::new(0.0, 2.0, 0.0), Mat3::IDENTITY, Vec3::ZERO, Vec3::ZERO);
        for _ in 0..240 {
            let cf = compute_force(&mgr, &body, Some(&hit), None, dt);
            body.v += (cf.force / body.mass + Vec3::new(0.0, -body.gravity, 0.0)) * dt;
            body.pos += body.v * dt;
            let alpha = body.inertia.inverse() * cf.torque;
            body.w += alpha * dt;
            body.rot = Mat3::from_quat((glam::Quat::from_scaled_axis(body.w * dt) * glam::Quat::from_mat3(&body.rot)).normalize());
        }
        assert!((body.v.x - 16.0).abs() < 0.5, "expected vx≈16, got {}", body.v.x);
        assert!((-body.rot.z_axis).dot(Vec3::X) > 0.95, "expected facing +X, got {:?}", -body.rot.z_axis);
    }

    #[test]
    fn air_controller_applies_one_shot_impulse_and_air_steer() {
        let dt = 1.0 / 240.0;
        let mut mgr = ManagerCfg {
            inst: Ref::new(),
            root_part: Ref::new(),
            active_controller: Ref::new(),
            ground_sensor: None,
            climb_sensor: None,
            base_move_speed: 16.0,
            base_turn_speed: 8.0,
            moving_direction: Vec3::NEG_Z,
            facing_direction: Vec3::NEG_Z,
            up_direction: Vec3::Y,
            kind: ActiveKind::Air(AirCfg { linear_impulse: Vec3::new(0.0, 500.0, 0.0), ..Default::default() }),
            impulse_applied: false,
        };
        let body = test_body(Vec3::new(0.0, 5.0, 0.0), Mat3::IDENTITY, Vec3::ZERO, Vec3::ZERO);
        let first = compute_force(&mgr, &body, None, None, dt);
        assert!((first.dv.y - 50.0).abs() < 1e-4, "expected dv.y=50, got {}", first.dv.y);
        assert!(first.force.z < -100.0, "expected air move force along -Z, got {:?}", first.force);
        mgr.impulse_applied = true;
        let second = compute_force(&mgr, &body, None, None, dt);
        assert_eq!(second.dv, Vec3::ZERO);
    }

    #[test]
    fn air_maintain_linear_momentum_does_not_brake_fast_dash() {
        let dt = 1.0 / 240.0;
        let mgr = ManagerCfg {
            inst: Ref::new(),
            root_part: Ref::new(),
            active_controller: Ref::new(),
            ground_sensor: None,
            climb_sensor: None,
            base_move_speed: 16.0,
            base_turn_speed: 8.0,
            moving_direction: Vec3::X,
            facing_direction: Vec3::X,
            up_direction: Vec3::Y,
            kind: ActiveKind::Air(AirCfg { maintain_linear_momentum: true, ..Default::default() }),
            impulse_applied: true,
        };
        let body = test_body(Vec3::new(0.0, 10.0, 0.0), Mat3::IDENTITY, Vec3::new(40.0, 0.0, 0.0), Vec3::ZERO);
        let cf = compute_force(&mgr, &body, None, None, dt);
        assert!(cf.force.x >= -1e-4, "MaintainLinearMomentum must not brake forward dash, got {:?}", cf.force);
    }

    #[test]
    fn ground_zero_friction_allows_ice_slide_and_swim_does_not_levitate_in_air() {
        let dt = 1.0 / 240.0;
        let hit = SensorHit {
            sensed_part: Some(Ref::new()),
            hit_frame: Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
            hit_normal: Vec3::Y,
            floor_friction: 0.0,
            floor_friction_weight: 1.0,
            ..Default::default()
        };
        let mut mgr = ground_mgr(Vec3::X, Vec3::X);
        mgr.kind = ActiveKind::Ground(GroundCfg { friction: 0.0, friction_weight: 1.0, ..Default::default() });
        let body = test_body(Vec3::new(0.0, 2.0, 0.0), Mat3::IDENTITY, Vec3::ZERO, Vec3::ZERO);
        let cf = compute_force(&mgr, &body, Some(&hit), None, dt);
        assert!(cf.force.x.abs() < 1e-4, "Friction=0 on Friction=0 floor must yield zero planar traction, got {:?}", cf.force);

        let swim = ManagerCfg {
            kind: ActiveKind::Swim(SwimCfg::default()),
            moving_direction: Vec3::Y,
            ..mgr
        };
        let dry = compute_force(&swim, &body, None, None, dt);
        assert_eq!(dry.force, Vec3::ZERO, "SwimController must not levitate in dry air");
        let mut wet_body = body;
        wet_body.submerged = true;
        let wet = compute_force(&swim, &wet_body, None, None, dt);
        assert!(wet.force.y > wet_body.mass * wet_body.gravity, "SwimController must propel upward when submerged");
    }
}
