//! 3D viewport adornments (Team Create collaborator camera gizmos), matching
//! Studio 0.748 `CloudEditAdornable` and
//! `AdornRender::sphere` / `AdornRender::ray`.
//!
//! Geometry (fixed world-space size, depth-tested against scene depth, alpha 0.25):
//! - Sphere: radius 0.75 studs, 18 longitude x 9 latitude segments
//!   (`20 deg` step).
//! - Look arrow (`RbxRay` origin `(0, 0, 1.2)`, dir `(0, 0, -3.0)`):
//!   - Cylinder shaft: length `3.0 / 1.3`, radius `(3.0 / 1.3) * 0.025`, 24 radial segments.
//!   - Cone head: height `(3.0 / 1.3) * 0.3`, base radius `(3.0 / 1.3) * 0.075`, 24 radial segments.

use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;
use glam::{Mat3, Mat4, Vec3};
use rustudio_core::math::Xform;

/// Sphere radius in studs.
pub const COLLAB_SPHERE_RADIUS: f32 = 0.75;
/// Look-ray local origin Z in studs.
pub const COLLAB_RAY_ORIGIN_Z: f32 = 1.2;
/// Look-ray local direction Z in studs.
pub const COLLAB_RAY_DIR_Z: f32 = -3.0;
/// Collaborator 3D gizmo alpha.
pub const COLLAB_GIZMO_ALPHA: f32 = 0.25;
/// `AdornRender::ray` shaft divisor.
const RAY_SHAFT_DIV: f32 = 1.3;
/// `AdornRender::ray` cylinder radius factor.
const RAY_CYL_RADIUS_K: f32 = 0.025;
/// `AdornRender::ray` cone height factor.
const RAY_CONE_HEIGHT_K: f32 = 0.3;
/// `AdornRender::ray` cone base radius factor.
const RAY_CONE_RADIUS_K: f32 = 0.075;
/// Sphere longitude segments (`2*pi / 0.34906584` = 18).
pub const SPHERE_LON_SEGS: u32 = 18;
/// Sphere latitude rings (`pi / 0.34906584` = 9).
pub const SPHERE_LAT_SEGS: u32 = 9;
/// Cylinder and cone radial segments.
pub const RADIAL_SEGS: u32 = 24;

/// Attachment widget sphere radius in studs. Studio renders an attachment as a
/// "small green sphere" (`Attachment.Visible` docs); the widget's arrows are
/// proportional to it.
pub const ATTACHMENT_SPHERE_RADIUS: f32 = 0.1875;
/// Attachment widget alpha: slightly see-through so the part behind it
/// still reads.
pub const ATTACHMENT_GIZMO_ALPHA: f32 = 0.8;
/// Attachment widget sphere colour (green, as `Attachment.Visible`).
pub const ATTACHMENT_SPHERE_COLOR: [f32; 3] = [0.0, 1.0, 0.0];
/// `Attachment.Axis` arrow: yellow (Roblox's constraint documentation calls
/// the Axis arrows yellow).
pub const ATTACHMENT_AXIS_COLOR: [f32; 3] = [1.0, 1.0, 0.0];
/// `Attachment.SecondaryAxis` arrow: orange (same documentation).
pub const ATTACHMENT_SECONDARY_COLOR: [f32; 3] = [1.0, 0.5, 0.0];
/// Arrow proportions in sphere radii, measured from a Studio capture of a
/// selected attachment: the shaft runs from 2 R behind the sphere to the cone
/// base at 3.2 R, the cone tip reaches 4.2 R, the shaft is 0.15 R thick and
/// the cone 0.3 R wide.
pub const ATTACHMENT_ARROW_TAIL_R: f32 = 2.0;
pub const ATTACHMENT_ARROW_TIP_R: f32 = 4.2;
pub const ATTACHMENT_ARROW_HEAD_LEN_R: f32 = 1.0;
pub const ATTACHMENT_ARROW_SHAFT_RADIUS_R: f32 = 0.15;
pub const ATTACHMENT_ARROW_HEAD_RADIUS_R: f32 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdornShape {
    Sphere,
    Cylinder,
    Cone,
    Box,
    Pyramid,
}

/// One 3D adornment mesh instance to draw in world space, depth-tested against
/// the scene depth buffer (`zIndex = -1`) unless `always_on_top` is set
/// (`alwaysOnTop = true`), as the attachment widget is.
#[derive(Clone, Copy, Debug)]
pub struct AdornDraw {
    pub xf: Xform,
    pub scale: Vec3,
    pub shape: AdornShape,
    /// Display-space RGB + alpha.
    pub color: [f32; 4],
    /// Skip the scene-depth test: the object draws over the scene.
    pub always_on_top: bool,
}

/// Build an orthonormal basis whose `+X` axis points along unit vector `dir`,
/// matching `AdornRender::ray`.
fn ray_basis(dir: Vec3) -> Mat3 {
    let x = dir.normalize_or_zero();
    if x == Vec3::ZERO {
        return Mat3::IDENTITY;
    }
    let up = if x.y.abs() < 0.7 { Vec3::Y } else { Vec3::X };
    let z = x.cross(up).normalize();
    let y = z.cross(x).normalize();
    Mat3::from_cols(x, y, z)
}

/// Build the 3 `AdornDraw`s (cylinder shaft, cone head, sphere) for one
/// collaborator camera at `xf` in `color` (`CollaboratorColor3`).
pub fn collaborator_camera_draws(xf: Xform, color: [f32; 3]) -> [AdornDraw; 3] {
    let col = [color[0], color[1], color[2], COLLAB_GIZMO_ALPHA];
    let origin_local = Vec3::new(0.0, 0.0, COLLAB_RAY_ORIGIN_Z);
    let dir_local = Vec3::new(0.0, 0.0, COLLAB_RAY_DIR_Z);
    let len = dir_local.length();
    let shaft_len = len / RAY_SHAFT_DIV;
    let inv_div = 1.0 / RAY_SHAFT_DIV;

    let world_dir = xf.rot * dir_local;
    let basis = ray_basis(world_dir);

    let cyl_center = xf.apply(origin_local + dir_local * (0.5 * inv_div));
    let cyl = AdornDraw {
        xf: Xform { pos: cyl_center, rot: basis },
        scale: Vec3::new(shaft_len * 0.5, shaft_len * RAY_CYL_RADIUS_K, shaft_len * RAY_CYL_RADIUS_K),
        shape: AdornShape::Cylinder,
        color: col,
        always_on_top: false,
    };

    let cone_base = xf.apply(origin_local + dir_local * inv_div);
    let cone = AdornDraw {
        xf: Xform { pos: cone_base, rot: basis },
        scale: Vec3::new(shaft_len * RAY_CONE_HEIGHT_K, shaft_len * RAY_CONE_RADIUS_K, shaft_len * RAY_CONE_RADIUS_K),
        shape: AdornShape::Cone,
        color: col,
        always_on_top: false,
    };

    let sphere = AdornDraw {
        xf,
        scale: Vec3::splat(COLLAB_SPHERE_RADIUS),
        shape: AdornShape::Sphere,
        color: col,
        always_on_top: false,
    };

    [cyl, cone, sphere]
}

/// A shaft and a cone head for one attachment axis, pointing along `dir`
/// from `pos`. The shaft passes through the attachment (the widget's arrows
/// start behind the sphere) and the cone sits at its far end.
fn attachment_arrow_draws(pos: Vec3, dir: Vec3, color: [f32; 3], on_top: bool) -> [AdornDraw; 2] {
    let r = ATTACHMENT_SPHERE_RADIUS;
    let dir = dir.normalize_or_zero();
    let dir = if dir == Vec3::ZERO { Vec3::X } else { dir };
    let basis = ray_basis(dir);
    let col = [color[0], color[1], color[2], ATTACHMENT_GIZMO_ALPHA];
    let tail = -ATTACHMENT_ARROW_TAIL_R * r;
    let head_base = (ATTACHMENT_ARROW_TIP_R - ATTACHMENT_ARROW_HEAD_LEN_R) * r;
    let head_len = ATTACHMENT_ARROW_HEAD_LEN_R * r;
    let shaft_center = pos + dir * (0.5 * (tail + head_base));
    let shaft_half = 0.5 * (head_base - tail);
    let shaft_radius = ATTACHMENT_ARROW_SHAFT_RADIUS_R * r;
    let head_radius = ATTACHMENT_ARROW_HEAD_RADIUS_R * r;
    [
        AdornDraw {
            xf: Xform { pos: shaft_center, rot: basis },
            scale: Vec3::new(shaft_half, shaft_radius, shaft_radius),
            shape: AdornShape::Cylinder,
            color: col,
            always_on_top: on_top,
        },
        AdornDraw {
            xf: Xform { pos: pos + dir * head_base, rot: basis },
            scale: Vec3::new(head_len, head_radius, head_radius),
            shape: AdornShape::Cone,
            color: col,
            always_on_top: on_top,
        },
    ]
}

/// The green sphere alone: what `Attachment.Visible` draws in Studio, also
/// while the attachment is not selected.
pub fn attachment_sphere_draw(xf: Xform) -> AdornDraw {
    AdornDraw {
        xf,
        scale: Vec3::splat(ATTACHMENT_SPHERE_RADIUS),
        shape: AdornShape::Sphere,
        color: [
            ATTACHMENT_SPHERE_COLOR[0],
            ATTACHMENT_SPHERE_COLOR[1],
            ATTACHMENT_SPHERE_COLOR[2],
            ATTACHMENT_GIZMO_ALPHA,
        ],
        always_on_top: true,
    }
}

/// The 5 draws of an attachment's selection widget at its world frame `xf`:
/// the green sphere, the yellow `Axis` arrow and the orange `SecondaryAxis`
/// arrow. Always on top, so an attachment inside a part (most of them) is
/// still visible. The arrows draw first and the sphere last, so the sphere
/// hides the shafts where they pass through it.
pub fn attachment_gizmo_draws(xf: Xform) -> [AdornDraw; 5] {
    let axis = attachment_arrow_draws(xf.pos, xf.rot.x_axis, ATTACHMENT_AXIS_COLOR, true);
    let secondary = attachment_arrow_draws(xf.pos, xf.rot.y_axis, ATTACHMENT_SECONDARY_COLOR, true);
    [axis[0], axis[1], secondary[0], secondary[1], attachment_sphere_draw(xf)]
}

/// Convert a Roblox `BrickColor` numeric code to display-space `[r, g, b]` in `0.0..=1.0`.
/// Unknown codes fall back to Medium stone grey (`194`).
pub fn brick_color_rgb(code: i32) -> [f32; 3] {
    let rgb = u16::try_from(code)
        .ok()
        .and_then(rbx_dom_weak::types::BrickColor::from_number)
        .map(crate::scene::brick_rgb)
        .unwrap_or([163, 162, 165]);
    [rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0]
}

/// Pure-data visualization parameters for [`constraint_gizmo_draws`],
/// populated by the viewport from a constraint instance's properties.
#[derive(Clone, Copy, Debug)]
pub struct ConstraintVizParams {
    /// `Enabled` property (disabled constraints render dimmer).
    pub enabled: bool,
    /// `Visible` property (for `Rod`/`Rope`/`Spring`/`TorsionSpring` whose solid
    /// strips are rendered by `effects_constraints`).
    pub visible: bool,
    /// Primary radius (`Radius` on Hinge / BallSocket / Universal / Spring / TorsionSpring).
    pub radius: f32,
    /// Primary size (`Size` on Prismatic / Cylindrical / PlaneConstraint).
    pub size: f32,
    /// Visual thickness (`Thickness` on Rod / Rope / Spring).
    pub thickness: f32,
    /// `LimitsEnabled`.
    pub limits_enabled: bool,
    /// Lower limit: `LowerAngle` (deg) for Hinge/Cylindrical, `LowerLimit` (studs)
    /// for Prismatic/Cylindrical, `MinLength` (studs) for Spring.
    pub lower_limit: f32,
    /// Upper limit: `UpperAngle` (deg) for Hinge/BallSocket/Cylindrical, `UpperLimit`
    /// (studs) for Prismatic/Cylindrical, `MaxAngle` (deg) for Universal/TorsionSpring,
    /// `MaxLength` (studs) for Spring.
    pub upper_limit: f32,
    /// `TwistLimitsEnabled` on `BallSocketConstraint`.
    pub twist_limits_enabled: bool,
    /// `TwistLowerAngle` (deg) on `BallSocketConstraint`.
    pub twist_lower_angle: f32,
    /// `TwistUpperAngle` (deg) on `BallSocketConstraint`.
    pub twist_upper_angle: f32,
    /// `LimitAngle0` (deg) on `RodConstraint`.
    pub limit_angle0: f32,
    /// `LimitAngle1` (deg) on `RodConstraint`.
    pub limit_angle1: f32,
    /// `ActuatorType` enum raw value: `0 = None`, `1 = Motor`, `2 = Servo`.
    pub actuator_type: u32,
    /// `AngularActuatorType` on `CylindricalConstraint`: `0 = None`, `1 = Motor`, `2 = Servo`.
    pub angular_actuator_type: u32,
    /// `InclinationAngle` (deg) on `CylindricalConstraint`.
    pub inclination_angle: f32,
    /// `RotationAxisVisible` on `CylindricalConstraint`.
    pub rotation_axis_visible: bool,
    /// `Coils` on `SpringConstraint` / `TorsionSpringConstraint`.
    pub coils: f32,
    /// `Length` (`Rod`/`Rope`) or `FreeLength` (`Spring`).
    pub length: f32,
    /// World-space directional vector for mover constraints (`VectorForce.Force`,
    /// `Torque.Torque`, `LinearVelocity.VectorVelocity`, `AngularVelocity.AngularVelocity`).
    pub vector: Vec3,
    /// Optional world-space target point (`AlignPosition.Position`,
    /// `AlignOrientation.LookAtPosition`).
    pub target_pos: Option<Vec3>,
    /// Scalar magnitude for `LineForce.Magnitude` or `LinearVelocity.LineVelocity`.
    pub magnitude: f32,
}

impl Default for ConstraintVizParams {
    fn default() -> Self {
        Self {
            enabled: true,
            visible: false,
            radius: 0.15,
            size: 0.15,
            thickness: 0.1,
            limits_enabled: false,
            lower_limit: 0.0,
            upper_limit: 45.0,
            twist_limits_enabled: false,
            twist_lower_angle: -45.0,
            twist_upper_angle: 45.0,
            limit_angle0: 90.0,
            limit_angle1: 90.0,
            actuator_type: 0,
            angular_actuator_type: 0,
            inclination_angle: 0.0,
            rotation_axis_visible: false,
            coils: 3.0,
            length: 5.0,
            vector: Vec3::ZERO,
            target_pos: None,
            magnitude: 0.0,
        }
    }
}

#[inline]
fn rgba(rgb: [f32; 3], a: f32) -> [f32; 4] {
    [rgb[0], rgb[1], rgb[2], a]
}

#[inline]
fn lighten(rgb: [f32; 3], t: f32) -> [f32; 3] {
    [
        rgb[0] + (1.0 - rgb[0]) * t,
        rgb[1] + (1.0 - rgb[1]) * t,
        rgb[2] + (1.0 - rgb[2]) * t,
    ]
}

fn perp_dir(preferred: Vec3, axis: Vec3) -> Vec3 {
    let p = preferred - axis * preferred.dot(axis);
    if p.length_squared() > 1e-6 {
        p.normalize()
    } else {
        axis.any_orthonormal_vector()
    }
}

fn sphere_draw(pos: Vec3, radius: f32, color: [f32; 4], on_top: bool) -> AdornDraw {
    AdornDraw {
        xf: Xform { pos, rot: Mat3::IDENTITY },
        scale: Vec3::splat(radius.max(1e-3)),
        shape: AdornShape::Sphere,
        color,
        always_on_top: on_top,
    }
}

fn segment_draw(a: Vec3, b: Vec3, radius: f32, color: [f32; 4], on_top: bool) -> Option<AdornDraw> {
    let delta = b - a;
    let len = delta.length();
    if len < 1e-5 {
        return None;
    }
    let r = radius.max(1e-3);
    Some(AdornDraw {
        xf: Xform { pos: (a + b) * 0.5, rot: ray_basis(delta / len) },
        scale: Vec3::new(len * 0.5, r, r),
        shape: AdornShape::Cylinder,
        color,
        always_on_top: on_top,
    })
}

fn cylinder_axis_draw(center: Vec3, axis: Vec3, half_len: f32, radius: f32, color: [f32; 4], on_top: bool) -> AdornDraw {
    let dir = axis.normalize_or(Vec3::X);
    let r = radius.max(1e-3);
    AdornDraw {
        xf: Xform { pos: center, rot: ray_basis(dir) },
        scale: Vec3::new(half_len.max(1e-3), r, r),
        shape: AdornShape::Cylinder,
        color,
        always_on_top: on_top,
    }
}

fn cone_draw(base: Vec3, dir: Vec3, height: f32, radius: f32, color: [f32; 4], on_top: bool) -> AdornDraw {
    let dir = dir.normalize_or(Vec3::X);
    let r = radius.max(1e-3);
    AdornDraw {
        xf: Xform { pos: base, rot: ray_basis(dir) },
        scale: Vec3::new(height.max(1e-3), r, r),
        shape: AdornShape::Cone,
        color,
        always_on_top: on_top,
    }
}

fn arrow_draws(origin: Vec3, dir: Vec3, length: f32, shaft_r: f32, color: [f32; 4], on_top: bool, out: &mut Vec<AdornDraw>) {
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO || length < 1e-4 {
        return;
    }
    let head_len = (length * 0.28).clamp(0.08, 0.45).min(length * 0.65);
    let shaft_len = (length - head_len).max(0.0);
    let head_base = origin + dir * shaft_len;
    if shaft_len > 1e-4 {
        if let Some(seg) = segment_draw(origin, head_base, shaft_r, color, on_top) {
            out.push(seg);
        }
    }
    out.push(cone_draw(head_base, dir, head_len, (shaft_r * 2.5).max(0.04), color, on_top));
}

fn double_arrow_draws(origin: Vec3, dir: Vec3, length: f32, shaft_r: f32, color: [f32; 4], on_top: bool, out: &mut Vec<AdornDraw>) {
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO || length < 1e-4 {
        return;
    }
    let head_len = (length * 0.22).clamp(0.08, 0.36).min(length * 0.35);
    let head_r = (shaft_r * 2.5).max(0.04);
    let base1 = origin + dir * (length - head_len * 2.0).max(0.0);
    let base2 = origin + dir * (length - head_len).max(0.0);
    if let Some(seg) = segment_draw(origin, base1, shaft_r, color, on_top) {
        out.push(seg);
    }
    out.push(cone_draw(base1, dir, head_len, head_r, color, on_top));
    out.push(cone_draw(base2, dir, head_len, head_r, color, on_top));
}

fn dashed_segment_draws(
    a: Vec3,
    b: Vec3,
    radius: f32,
    dash_len: f32,
    gap_len: f32,
    color: [f32; 4],
    on_top: bool,
    out: &mut Vec<AdornDraw>,
) {
    let delta = b - a;
    let dist = delta.length();
    if dist < 1e-4 {
        return;
    }
    let dir = delta / dist;
    let period = (dash_len + gap_len).max(0.05);
    let count = ((dist / period).ceil() as usize).clamp(1, 24);
    let step = dist / count as f32;
    let dash = (step * (dash_len / period)).min(step * 0.85);
    for i in 0..count {
        let t0 = i as f32 * step;
        let t1 = (t0 + dash).min(dist);
        if let Some(seg) = segment_draw(a + dir * t0, a + dir * t1, radius, color, on_top) {
            out.push(seg);
        }
    }
}

fn limit_cone_draws(apex: Vec3, dir: Vec3, angle_deg: f32, slant_len: f32, color: [f32; 4], on_top: bool, out: &mut Vec<AdornDraw>) {
    let dir = dir.normalize_or_zero();
    if dir == Vec3::ZERO || !angle_deg.is_finite() {
        return;
    }
    let deg = angle_deg.clamp(0.5, 179.0);
    if deg <= 88.0 {
        let rad = deg.to_radians();
        let h = (slant_len * rad.cos()).max(0.02);
        let r = (slant_len * rad.sin()).max(0.02);
        // Unit cone has base at x=0 and tip at x=1; orient along -dir from
        // `apex + dir * h` so its apex sits at `apex` and opens along +dir.
        out.push(cone_draw(apex + dir * h, -dir, h, r, color, on_top));
    } else {
        out.push(cylinder_axis_draw(apex, dir, 0.015, slant_len.max(0.1), color, on_top));
        if deg < 177.0 {
            let back_rad = (180.0 - deg).to_radians();
            let h = (slant_len * back_rad.cos()).max(0.02);
            let r = (slant_len * back_rad.sin()).max(0.02);
            let mut back_col = color;
            back_col[3] *= 0.65;
            out.push(cone_draw(apex - dir * h, dir, h, r, back_col, on_top));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn arc_ticks_draws(
    center: Vec3,
    axis: Vec3,
    zero_dir: Vec3,
    lower_deg: f32,
    upper_deg: f32,
    radius: f32,
    tube_r: f32,
    color: [f32; 4],
    on_top: bool,
    out: &mut Vec<AdornDraw>,
) {
    let axis = axis.normalize_or_zero();
    if axis == Vec3::ZERO || !lower_deg.is_finite() || !upper_deg.is_finite() {
        return;
    }
    let zero = perp_dir(zero_dir, axis);
    let lo = lower_deg.clamp(-360.0, 360.0);
    let hi = upper_deg.clamp(-360.0, 360.0);
    let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
    let point_at = |deg: f32| center + (Mat3::from_axis_angle(axis, deg.to_radians()) * zero) * radius;
    let p_lo = point_at(lo);
    let p_hi = point_at(hi);
    if let Some(s) = segment_draw(center, p_lo, tube_r, color, on_top) {
        out.push(s);
    }
    if let Some(s) = segment_draw(center, p_hi, tube_r, color, on_top) {
        out.push(s);
    }
    let span = (hi - lo).abs();
    if span > 1.0 {
        let segs = ((span / 15.0).ceil() as usize).clamp(2, 24);
        let mut prev = p_lo;
        for i in 1..=segs {
            let deg = lo + (hi - lo) * (i as f32 / segs as f32);
            let cur = point_at(deg);
            if let Some(s) = segment_draw(prev, cur, tube_r * 0.85, color, on_top) {
                out.push(s);
            }
            prev = cur;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rotational_actuator_draws(
    center: Vec3,
    axis: Vec3,
    ref_dir: Vec3,
    radius: f32,
    actuator_type: u32,
    alpha: f32,
    on_top: bool,
    out: &mut Vec<AdornDraw>,
) {
    if actuator_type == 0 {
        return;
    }
    let axis = axis.normalize_or(Vec3::X);
    let zero = perp_dir(ref_dir, axis);
    let col = if actuator_type == 2 {
        rgba([0.20, 0.85, 1.0], alpha)
    } else {
        rgba([1.0, 0.85, 0.15], alpha)
    };
    let tube_r = (radius * 0.08).clamp(0.025, 0.06);
    let arc_deg = 120.0_f32;
    let segs = 6usize;
    let pt = |deg: f32| center + (Mat3::from_axis_angle(axis, deg.to_radians()) * zero) * radius;
    let mut prev = pt(0.0);
    for i in 1..=segs {
        let cur = pt(arc_deg * (i as f32 / segs as f32));
        if let Some(s) = segment_draw(prev, cur, tube_r, col, on_top) {
            out.push(s);
        }
        prev = cur;
    }
    let end_rad = (Mat3::from_axis_angle(axis, arc_deg.to_radians()) * zero).normalize_or(zero);
    let tangent = axis.cross(end_rad).normalize_or(zero);
    out.push(cone_draw(
        prev,
        tangent,
        (radius * 0.38).clamp(0.12, 0.35),
        (tube_r * 2.5).max(0.055),
        col,
        on_top,
    ));
}

fn scaled_arrow_len(mag: f32) -> f32 {
    if !mag.is_finite() || mag.abs() < 1e-4 {
        1.2
    } else {
        (0.65 + (1.0 + mag.abs()).ln() * 0.45).clamp(0.65, 4.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn prismatic_rail_draws(
    xf0: Xform,
    xf1: Option<Xform>,
    details: &ConstraintVizParams,
    base_col: [f32; 4],
    soft_col: [f32; 4],
    accent_col: [f32; 4],
    base_alpha: f32,
    on_top: bool,
    out: &mut Vec<AdornDraw>,
) {
    let ax0 = xf0.rot.x_axis.normalize_or(Vec3::X);
    let s = details.size.clamp(0.05, 1.5);
    let (mut lo, mut hi) = if details.limits_enabled && details.upper_limit >= details.lower_limit {
        (details.lower_limit.clamp(-50.0, 50.0), details.upper_limit.clamp(-50.0, 50.0))
    } else if let Some(x1) = xf1 {
        let proj = (x1.pos - xf0.pos).dot(ax0).clamp(-50.0, 50.0);
        (proj.min(-0.6), proj.max(0.6))
    } else {
        (-0.8, 0.8)
    };
    if (hi - lo).abs() < 0.2 {
        let mid = (lo + hi) * 0.5;
        lo = mid - 0.4;
        hi = mid + 0.4;
    }
    if let Some(rail) = segment_draw(xf0.pos + ax0 * lo, xf0.pos + ax0 * hi, (s * 0.42).max(0.04), base_col, on_top) {
        out.push(rail);
    }
    out.push(cylinder_axis_draw(xf0.pos, ax0, (s * 0.9).max(0.14), (s * 0.95).max(0.11), accent_col, on_top));
    if let Some(x1) = xf1 {
        let on_rail = xf0.pos + ax0 * (x1.pos - xf0.pos).dot(ax0);
        out.push(cylinder_axis_draw(x1.pos, ax0, (s * 0.75).max(0.11), (s * 0.78).max(0.09), soft_col, on_top));
        if x1.pos.distance(on_rail) > 0.02 {
            if let Some(seg) = segment_draw(on_rail, x1.pos, 0.025, soft_col, on_top) {
                out.push(seg);
            }
        }
    }
    if details.limits_enabled {
        let disc_r = (s * 1.8).max(0.26);
        out.push(cylinder_axis_draw(xf0.pos + ax0 * lo, ax0, 0.03, disc_r, accent_col, on_top));
        out.push(cylinder_axis_draw(xf0.pos + ax0 * hi, ax0, 0.03, disc_r, accent_col, on_top));
    }
    if details.actuator_type != 0 {
        let act_col = if details.actuator_type == 2 {
            rgba([0.20, 0.85, 1.0], base_alpha)
        } else {
            rgba([1.0, 0.85, 0.15], base_alpha)
        };
        let off = perp_dir(xf0.rot.y_axis, ax0) * (s * 1.45 + 0.16);
        arrow_draws(xf0.pos + off, ax0, (s * 4.0).clamp(0.7, 1.6), (s * 0.25).clamp(0.03, 0.07), act_col, on_top, out);
    }
}

/// Build the 3D adornment draws for a `Bone` at world transform `bone_xf`,
/// with tapered octahedral bone prisms pointing to each child `Bone` position.
///
/// Highlights in cyan/mint with local `Axis`/`SecondaryAxis` arrows when selected;
/// soft blue-green otherwise.
pub fn bone_gizmo_draws(bone_xf: Xform, child_positions: &[Vec3], selected: bool, on_top: bool) -> Vec<AdornDraw> {
    let mut out = Vec::with_capacity(1 + child_positions.len() * 2 + if selected { 4 } else { 0 });
    let (body_rgb, alpha, joint_r) = if selected {
        ([0.20, 0.96, 0.84], 0.88, 0.17)
    } else {
        ([0.34, 0.72, 0.76], 0.68, 0.13)
    };
    let body_col = rgba(body_rgb, alpha * 0.82);
    let joint_col = rgba(lighten(body_rgb, 0.18), alpha);

    for &child_pos in child_positions {
        let delta = child_pos - bone_xf.pos;
        let dist = delta.length();
        if dist < 1e-4 {
            continue;
        }
        let dir = delta / dist;
        let split = (dist * 0.16).min(0.25);
        let collar = bone_xf.pos + dir * split;
        let collar_r = (dist * 0.085).clamp(0.055, 0.22);
        out.push(cone_draw(collar, -dir, split, collar_r, body_col, on_top));
        out.push(cone_draw(collar, dir, (dist - split).max(1e-3), collar_r, body_col, on_top));
    }

    if selected {
        out.extend(attachment_arrow_draws(bone_xf.pos, bone_xf.rot.x_axis, ATTACHMENT_AXIS_COLOR, on_top));
        out.extend(attachment_arrow_draws(bone_xf.pos, bone_xf.rot.y_axis, ATTACHMENT_SECONDARY_COLOR, on_top));
    }

    out.push(sphere_draw(bone_xf.pos, joint_r, joint_col, on_top));
    out
}

/// Build the 3D adornment draws for `Show Welds` (`Alt+W`) between `p0` and `p1`.
///
/// Active welds render in Studio green (`[0.18, 0.85, 0.32]`), disabled welds
/// in muted grey (`[0.55, 0.55, 0.58]`), with endpoint dots, a link cylinder,
/// and a midpoint marker (plus a collar disc for `RigidConstraint`).
pub fn weld_gizmo_draws(p0: Vec3, p1: Vec3, active: bool, is_rigid_constraint: bool, on_top: bool) -> Vec<AdornDraw> {
    let mut out = Vec::with_capacity(5);
    let (rgb, alpha) = if active {
        if is_rigid_constraint {
            ([0.16, 0.86, 0.52], 0.86)
        } else {
            ([0.18, 0.85, 0.32], 0.85)
        }
    } else {
        ([0.55, 0.55, 0.58], 0.55)
    };
    let line_col = rgba(rgb, alpha);
    let dot_col = rgba(lighten(rgb, 0.15), (alpha + 0.08).min(1.0));
    let mid = (p0 + p1) * 0.5;
    let delta = p1 - p0;
    let dist = delta.length();

    if let Some(seg) = segment_draw(p0, p1, 0.038, line_col, on_top) {
        out.push(seg);
    }
    if is_rigid_constraint && dist > 0.15 {
        out.push(cylinder_axis_draw(mid, delta / dist, 0.045, 0.13, dot_col, on_top));
    }
    out.push(sphere_draw(p0, 0.10, dot_col, on_top));
    if dist > 1e-3 {
        out.push(sphere_draw(p1, 0.10, dot_col, on_top));
    }
    out.push(sphere_draw(mid, 0.135, line_col, on_top));
    out
}

/// Build Studio-accurate 3D adornment draws for any Roblox mechanical, rigid,
/// collision, or mover constraint class.
pub fn constraint_gizmo_draws(
    class: &str,
    xf0: Xform,
    xf1: Option<Xform>,
    color: [f32; 3],
    details: &ConstraintVizParams,
    show_details: bool,
    on_top: bool,
) -> Vec<AdornDraw> {
    let mut out = Vec::new();
    let base_alpha = if details.enabled { 0.85 } else { 0.42 };
    let base_col = rgba(color, base_alpha);
    let soft_col = rgba(color, base_alpha * 0.55);
    let cone_col = rgba(color, if details.enabled { 0.30 } else { 0.16 });
    let accent_col = rgba(lighten(color, 0.35), (base_alpha + 0.08).min(1.0));

    match class {
        "HingeConstraint" => {
            let ax0 = xf0.rot.x_axis.normalize_or(Vec3::X);
            let r = details.radius.clamp(0.05, 2.0);
            let half_len = (r * 2.4).max(0.42);
            out.push(cylinder_axis_draw(xf0.pos, ax0, half_len, r, base_col, on_top));
            if let Some(x1) = xf1 {
                let ax1 = x1.rot.x_axis.normalize_or(Vec3::X);
                if x1.pos.distance(xf0.pos) > 0.02 || ax0.dot(ax1) < 0.999 {
                    out.push(cylinder_axis_draw(x1.pos, ax1, half_len * 0.85, r * 0.78, soft_col, on_top));
                }
                if x1.pos.distance(xf0.pos) > 0.02 {
                    if let Some(s) = segment_draw(xf0.pos, x1.pos, (r * 0.25).clamp(0.022, 0.07), soft_col, on_top) {
                        out.push(s);
                    }
                }
            }
            if details.limits_enabled {
                let arc_r = (r * 3.0).max(0.75);
                arc_ticks_draws(
                    xf0.pos,
                    ax0,
                    xf0.rot.y_axis,
                    details.lower_limit,
                    details.upper_limit,
                    arc_r,
                    (r * 0.18).clamp(0.025, 0.07),
                    accent_col,
                    on_top,
                    &mut out,
                );
                if let Some(x1) = xf1 {
                    let cur = perp_dir(x1.rot.y_axis, ax0);
                    if let Some(s) = segment_draw(
                        xf0.pos,
                        xf0.pos + cur * (arc_r * 0.92),
                        (r * 0.16).clamp(0.022, 0.06),
                        rgba([1.0, 0.55, 0.12], base_alpha),
                        on_top,
                    ) {
                        out.push(s);
                    }
                }
            }
            rotational_actuator_draws(
                xf0.pos,
                ax0,
                xf0.rot.y_axis,
                (r * 1.9).max(0.45),
                details.actuator_type,
                base_alpha,
                on_top,
                &mut out,
            );
        }

        "BallSocketConstraint" => {
            let ax0 = xf0.rot.x_axis.normalize_or(Vec3::X);
            let r = details.radius.clamp(0.06, 2.0);
            if details.limits_enabled {
                let slant = (r * 5.0).max(1.15);
                limit_cone_draws(xf0.pos, ax0, details.upper_limit, slant, cone_col, on_top, &mut out);
                let swing_ax = xf1.map(|x| x.rot.x_axis.normalize_or(ax0)).unwrap_or(ax0);
                if let Some(s) = segment_draw(
                    xf0.pos,
                    xf0.pos + swing_ax * slant,
                    (r * 0.16).clamp(0.025, 0.06),
                    accent_col,
                    on_top,
                ) {
                    out.push(s);
                }
            }
            if details.twist_limits_enabled {
                let twist_r = (r * 3.2).max(0.65);
                let twist_col = rgba([1.0, 0.58, 0.18], base_alpha);
                arc_ticks_draws(
                    xf0.pos,
                    ax0,
                    xf0.rot.y_axis,
                    details.twist_lower_angle,
                    details.twist_upper_angle,
                    twist_r,
                    (r * 0.15).clamp(0.022, 0.055),
                    twist_col,
                    on_top,
                    &mut out,
                );
                let twist_dir = perp_dir(xf0.rot.y_axis, ax0);
                if let Some(s) = segment_draw(
                    xf0.pos,
                    xf0.pos + twist_dir * twist_r,
                    (r * 0.18).clamp(0.025, 0.06),
                    accent_col,
                    on_top,
                ) {
                    out.push(s);
                }
            }
            out.push(sphere_draw(xf0.pos, r, base_col, on_top));
            if let Some(x1) = xf1 {
                if x1.pos.distance(xf0.pos) > 0.02 {
                    if let Some(s) = segment_draw(xf0.pos, x1.pos, (r * 0.22).clamp(0.025, 0.07), soft_col, on_top) {
                        out.push(s);
                    }
                    out.push(sphere_draw(x1.pos, r * 0.72, soft_col, on_top));
                }
            }
        }

        "PrismaticConstraint" | "SlidingBallConstraint" => {
            prismatic_rail_draws(xf0, xf1, details, base_col, soft_col, accent_col, base_alpha, on_top, &mut out);
        }

        "CylindricalConstraint" => {
            prismatic_rail_draws(xf0, xf1, details, base_col, soft_col, accent_col, base_alpha, on_top, &mut out);
            let ax0 = xf0.rot.x_axis.normalize_or(Vec3::X);
            let z0 = xf0.rot.z_axis.normalize_or(Vec3::Z);
            let s = details.size.clamp(0.05, 1.5);
            let rot_ax = (Mat3::from_axis_angle(z0, details.inclination_angle.to_radians()) * ax0).normalize_or(ax0);
            let collar_pos = xf1.map(|x| x.pos).unwrap_or(xf0.pos);
            out.push(cylinder_axis_draw(collar_pos, rot_ax, (s * 1.35).max(0.24), (s * 1.25).max(0.18), cone_col, on_top));
            if details.rotation_axis_visible || show_details {
                arrow_draws(
                    collar_pos - rot_ax * (s * 2.0).max(0.35),
                    rot_ax,
                    (s * 4.5).max(0.95),
                    (s * 0.22).clamp(0.025, 0.06),
                    accent_col,
                    on_top,
                    &mut out,
                );
            }
            rotational_actuator_draws(
                collar_pos,
                rot_ax,
                xf0.rot.y_axis,
                (s * 2.1).max(0.45),
                details.angular_actuator_type,
                base_alpha,
                on_top,
                &mut out,
            );
        }

        "UniversalConstraint" => {
            let r = details.radius.clamp(0.06, 1.5);
            let bar_half = (r * 3.2).max(0.55);
            let bar_r = (r * 0.35).max(0.04);
            if details.limits_enabled {
                limit_cone_draws(xf0.pos, xf0.rot.x_axis, details.upper_limit, (r * 5.0).max(1.1), cone_col, on_top, &mut out);
            }
            out.push(cylinder_axis_draw(xf0.pos, xf0.rot.y_axis, bar_half, bar_r, base_col, on_top));
            let (p1, y1) = xf1.map(|x| (x.pos, x.rot.y_axis)).unwrap_or((xf0.pos, xf0.rot.z_axis));
            out.push(cylinder_axis_draw(p1, y1, bar_half, bar_r, accent_col, on_top));
            if p1.distance(xf0.pos) > 0.02 {
                if let Some(s) = segment_draw(xf0.pos, p1, (r * 0.22).clamp(0.025, 0.06), soft_col, on_top) {
                    out.push(s);
                }
            }
            out.push(sphere_draw(xf0.pos, r, base_col, on_top));
        }

        "PlaneConstraint" | "Plane" => {
            let n = xf0.rot.x_axis.normalize_or(Vec3::X);
            let plane_r = (details.size * 4.0).clamp(0.75, 2.8);
            out.push(cylinder_axis_draw(xf0.pos, n, 0.015, plane_r, cone_col, on_top));
            arrow_draws(xf0.pos, n, plane_r * 0.65, 0.035, base_col, on_top, &mut out);
            out.push(sphere_draw(xf0.pos, 0.10, accent_col, on_top));
            if let Some(x1) = xf1 {
                let d = (x1.pos - xf0.pos).dot(n);
                let proj = x1.pos - n * d;
                if d.abs() > 0.02 {
                    if let Some(s) = segment_draw(x1.pos, proj, 0.03, accent_col, on_top) {
                        out.push(s);
                    }
                }
                if proj.distance(xf0.pos) > 0.02 {
                    if let Some(s) = segment_draw(xf0.pos, proj, 0.025, soft_col, on_top) {
                        out.push(s);
                    }
                }
                out.push(sphere_draw(x1.pos, 0.10, base_col, on_top));
            }
        }

        "RodConstraint" | "RopeConstraint" | "SpringConstraint" => {
            let r_end = (details.thickness * 0.85).clamp(0.08, 0.25);
            out.push(sphere_draw(xf0.pos, r_end, base_col, on_top));
            if let Some(x1) = xf1 {
                out.push(sphere_draw(x1.pos, r_end, base_col, on_top));
                if class == "RodConstraint" && details.limits_enabled {
                    let slant = (r_end * 6.0).clamp(0.75, 1.4);
                    limit_cone_draws(xf0.pos, xf0.rot.x_axis, details.limit_angle0, slant, cone_col, on_top, &mut out);
                    limit_cone_draws(x1.pos, x1.rot.x_axis, details.limit_angle1, slant, cone_col, on_top, &mut out);
                }
                if class == "SpringConstraint" && details.limits_enabled {
                    let dir = (x1.pos - xf0.pos).normalize_or(xf0.rot.x_axis);
                    let disc_r = (details.radius * 1.15).clamp(0.2, 1.8);
                    if details.lower_limit > 0.0 && details.lower_limit.is_finite() {
                        out.push(cylinder_axis_draw(xf0.pos + dir * details.lower_limit.min(50.0), dir, 0.025, disc_r, accent_col, on_top));
                    }
                    if details.upper_limit > 0.0 && details.upper_limit.is_finite() {
                        out.push(cylinder_axis_draw(xf0.pos + dir * details.upper_limit.min(50.0), dir, 0.025, disc_r, accent_col, on_top));
                    }
                }
                if !details.visible || show_details {
                    let guide_r = (details.thickness * 0.35).clamp(0.025, 0.09);
                    let guide_col = if details.visible { soft_col } else { base_col };
                    match class {
                        "RodConstraint" => {
                            if let Some(s) = segment_draw(xf0.pos, x1.pos, guide_r, guide_col, on_top) {
                                out.push(s);
                            }
                        }
                        "RopeConstraint" => {
                            let dist = xf0.pos.distance(x1.pos);
                            if !details.visible && details.length.is_finite() && details.length > dist + 0.05 {
                                let sag = ((details.length * details.length - dist * dist).max(0.0).sqrt() * 0.35)
                                    .min(details.length * 0.45);
                                let segs = 8usize;
                                let mut prev = xf0.pos;
                                for i in 1..=segs {
                                    let t = i as f32 / segs as f32;
                                    let drop = 4.0 * t * (1.0 - t) * sag;
                                    let cur = xf0.pos.lerp(x1.pos, t) - Vec3::Y * drop;
                                    if let Some(s) = segment_draw(prev, cur, guide_r, guide_col, on_top) {
                                        out.push(s);
                                    }
                                    prev = cur;
                                }
                            } else {
                                let r = if details.visible { guide_r * 0.75 } else { guide_r };
                                dashed_segment_draws(xf0.pos, x1.pos, r, 0.35, 0.24, guide_col, on_top, &mut out);
                            }
                        }
                        "SpringConstraint" => {
                            let r = if details.visible { guide_r * 0.7 } else { guide_r };
                            if let Some(s) = segment_draw(xf0.pos, x1.pos, r, guide_col, on_top) {
                                out.push(s);
                            }
                            if !details.visible {
                                let dir = (x1.pos - xf0.pos).normalize_or(xf0.rot.x_axis);
                                let ring_r = details.radius.clamp(0.12, 1.2);
                                for t in [0.25_f32, 0.5, 0.75] {
                                    out.push(cylinder_axis_draw(xf0.pos.lerp(x1.pos, t), dir, 0.02, ring_r, cone_col, on_top));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        "TorsionSpringConstraint" => {
            let ax = xf0.rot.y_axis.normalize_or(Vec3::Y);
            let zero = perp_dir(xf0.rot.x_axis, ax);
            let binorm = ax.cross(zero).normalize_or_zero();
            let r = details.radius.clamp(0.15, 2.5);
            out.push(cylinder_axis_draw(
                xf0.pos,
                ax,
                (r * 0.55).max(0.22),
                (r * 0.12).clamp(0.025, 0.08),
                base_col,
                on_top,
            ));
            if !details.visible || show_details {
                let coils = details.coils.clamp(1.0, 5.0);
                let segs = (coils * 12.0).round().clamp(12.0, 48.0) as usize;
                let r_in = r * 0.3;
                let tube_r = (r * 0.07).clamp(0.02, 0.06);
                let spiral_col = if details.visible { soft_col } else { base_col };
                let pt = |t: f32| {
                    let a = t * coils * std::f32::consts::TAU;
                    let rad = r_in + (r - r_in) * t;
                    xf0.pos + (zero * a.cos() + binorm * a.sin()) * rad
                };
                let mut prev = pt(0.0);
                for i in 1..=segs {
                    let cur = pt(i as f32 / segs as f32);
                    if let Some(s) = segment_draw(prev, cur, tube_r, spiral_col, on_top) {
                        out.push(s);
                    }
                    prev = cur;
                }
            }
            if details.limits_enabled {
                let max_ang = details.upper_limit.abs().clamp(1.0, 180.0);
                arc_ticks_draws(
                    xf0.pos,
                    ax,
                    zero,
                    -max_ang,
                    max_ang,
                    r * 1.25,
                    (r * 0.08).clamp(0.022, 0.055),
                    accent_col,
                    on_top,
                    &mut out,
                );
            }
            if let Some(x1) = xf1 {
                if x1.pos.distance(xf0.pos) > 0.02 {
                    if let Some(s) = segment_draw(xf0.pos, x1.pos, 0.025, soft_col, on_top) {
                        out.push(s);
                    }
                    out.push(sphere_draw(x1.pos, 0.09, soft_col, on_top));
                }
            }
        }

        "RigidConstraint" | "AnimationConstraint" => {
            let link_rgb = if class == "AnimationConstraint" {
                if details.enabled { [0.14, 0.84, 0.90] } else { [0.46, 0.62, 0.64] }
            } else {
                color
            };
            let link_col = rgba(link_rgb, base_alpha);
            let end_col = rgba(lighten(link_rgb, 0.18), (base_alpha + 0.08).min(1.0));
            out.push(sphere_draw(xf0.pos, 0.12, end_col, on_top));
            if let Some(x1) = xf1 {
                let dist = xf0.pos.distance(x1.pos);
                if dist > 1e-3 {
                    if let Some(s) = segment_draw(xf0.pos, x1.pos, 0.045, link_col, on_top) {
                        out.push(s);
                    }
                    out.push(cylinder_axis_draw((xf0.pos + x1.pos) * 0.5, (x1.pos - xf0.pos) / dist, 0.075, 0.095, end_col, on_top));
                    out.push(sphere_draw(x1.pos, 0.12, end_col, on_top));
                } else {
                    out.push(cylinder_axis_draw(xf0.pos, xf0.rot.x_axis, 0.18, 0.06, link_col, on_top));
                }
            } else {
                out.push(cylinder_axis_draw(xf0.pos, xf0.rot.x_axis, 0.18, 0.06, link_col, on_top));
            }
        }

        "NoCollisionConstraint" => {
            let nc_rgb = if details.enabled { [0.95, 0.30, 0.16] } else { [0.62, 0.42, 0.38] };
            let nc_col = rgba(nc_rgb, base_alpha);
            let dot_col = rgba(lighten(nc_rgb, 0.15), (base_alpha + 0.08).min(1.0));
            out.push(sphere_draw(xf0.pos, 0.13, dot_col, on_top));
            if let Some(x1) = xf1 {
                out.push(sphere_draw(x1.pos, 0.13, dot_col, on_top));
                dashed_segment_draws(xf0.pos, x1.pos, 0.04, 0.35, 0.25, nc_col, on_top, &mut out);
                let mid = (xf0.pos + x1.pos) * 0.5;
                let link_dir = (x1.pos - xf0.pos).normalize_or(Vec3::X);
                let u = perp_dir(Vec3::Y, link_dir);
                let v = link_dir.cross(u).normalize_or(Vec3::Z);
                out.push(cylinder_axis_draw(mid, (u + v).normalize(), 0.24, 0.035, dot_col, on_top));
                out.push(cylinder_axis_draw(mid, (u - v).normalize(), 0.24, 0.035, dot_col, on_top));
            }
        }

        "VectorForce" | "LinearVelocity" => {
            out.push(sphere_draw(xf0.pos, 0.11, accent_col, on_top));
            let (dir, len) = if details.vector.length_squared() > 1e-8 {
                (details.vector.normalize(), scaled_arrow_len(details.vector.length()))
            } else {
                (xf0.rot.x_axis.normalize_or(Vec3::X), scaled_arrow_len(details.magnitude))
            };
            arrow_draws(xf0.pos, dir, len, 0.048, base_col, on_top, &mut out);
        }

        "Torque" | "AngularVelocity" => {
            out.push(sphere_draw(xf0.pos, 0.11, accent_col, on_top));
            let (axis, len) = if details.vector.length_squared() > 1e-8 {
                (details.vector.normalize(), scaled_arrow_len(details.vector.length()))
            } else {
                (xf0.rot.x_axis.normalize_or(Vec3::Y), 1.35)
            };
            double_arrow_draws(xf0.pos, axis, len, 0.045, base_col, on_top, &mut out);
            let spin_kind = if class == "Torque" { 1 } else { 2 };
            rotational_actuator_draws(xf0.pos + axis * (len * 0.35), axis, xf0.rot.y_axis, 0.36, spin_kind, base_alpha, on_top, &mut out);
        }

        "LineForce" => {
            out.push(sphere_draw(xf0.pos, 0.11, accent_col, on_top));
            if let Some(x1) = xf1 {
                out.push(sphere_draw(x1.pos, 0.11, soft_col, on_top));
                let delta = x1.pos - xf0.pos;
                let dist = delta.length();
                if dist > 1e-3 {
                    dashed_segment_draws(xf0.pos, x1.pos, 0.028, 0.35, 0.25, soft_col, on_top, &mut out);
                    let dir = (delta / dist) * if details.magnitude < 0.0 { -1.0 } else { 1.0 };
                    let len = scaled_arrow_len(details.magnitude).min(dist.max(0.8));
                    arrow_draws(xf0.pos, dir, len, 0.045, base_col, on_top, &mut out);
                }
            } else {
                arrow_draws(xf0.pos, xf0.rot.x_axis, scaled_arrow_len(details.magnitude), 0.045, base_col, on_top, &mut out);
            }
        }

        "AlignPosition" => {
            out.push(sphere_draw(xf0.pos, 0.12, accent_col, on_top));
            if let Some(tpos) = xf1.map(|x| x.pos).or(details.target_pos) {
                out.push(sphere_draw(tpos, 0.12, base_col, on_top));
                let delta = tpos - xf0.pos;
                let dist = delta.length();
                if dist > 0.02 {
                    dashed_segment_draws(xf0.pos, tpos, 0.032, 0.35, 0.22, soft_col, on_top, &mut out);
                    arrow_draws(xf0.pos, delta / dist, dist.min(1.6), 0.042, base_col, on_top, &mut out);
                }
            }
        }

        "AlignOrientation" => {
            out.push(sphere_draw(xf0.pos, 0.11, accent_col, on_top));
            arrow_draws(xf0.pos, xf0.rot.x_axis, 0.9, 0.038, base_col, on_top, &mut out);
            arrow_draws(xf0.pos, xf0.rot.y_axis, 0.65, 0.032, accent_col, on_top, &mut out);
            if let Some(x1) = xf1 {
                out.push(sphere_draw(x1.pos, 0.10, soft_col, on_top));
                arrow_draws(x1.pos, x1.rot.x_axis, 0.8, 0.032, soft_col, on_top, &mut out);
                arrow_draws(x1.pos, x1.rot.y_axis, 0.55, 0.026, soft_col, on_top, &mut out);
                if xf0.pos.distance(x1.pos) > 0.02 {
                    dashed_segment_draws(xf0.pos, x1.pos, 0.026, 0.35, 0.25, soft_col, on_top, &mut out);
                }
            } else if let Some(look_at) = details.target_pos {
                out.push(sphere_draw(look_at, 0.11, base_col, on_top));
                let delta = look_at - xf0.pos;
                let dist = delta.length();
                if dist > 0.02 {
                    dashed_segment_draws(xf0.pos, look_at, 0.026, 0.35, 0.25, soft_col, on_top, &mut out);
                    arrow_draws(xf0.pos, delta / dist, dist.min(1.4), 0.038, base_col, on_top, &mut out);
                }
            }
        }

        _ => {
            out.push(sphere_draw(xf0.pos, 0.12, base_col, on_top));
            if let Some(x1) = xf1 {
                if let Some(s) = segment_draw(xf0.pos, x1.pos, 0.035, soft_col, on_top) {
                    out.push(s);
                }
                out.push(sphere_draw(x1.pos, 0.12, base_col, on_top));
            }
        }
    }

    out
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AdornVertex {
    pos: [f32; 3],
    normal: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct AdornInst {
    r0: [f32; 4],
    r1: [f32; 4],
    r2: [f32; 4],
    scale: [f32; 4],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    view_proj: [[f32; 4]; 4],
    light_dir: [f32; 4],
    cam_pos: [f32; 4],
}

struct GpuMesh {
    vb: wgpu::Buffer,
    ib: wgpu::Buffer,
    indices: u32,
}

fn build_sphere_mesh() -> (Vec<AdornVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    for lat in 0..=SPHERE_LAT_SEGS {
        let theta = (lat as f32 / SPHERE_LAT_SEGS as f32) * std::f32::consts::PI;
        let sin_t = theta.sin();
        let cos_t = theta.cos();
        for lon in 0..=SPHERE_LON_SEGS {
            let phi = (lon as f32 / SPHERE_LON_SEGS as f32) * std::f32::consts::TAU;
            let n = [sin_t * phi.cos(), cos_t, sin_t * phi.sin()];
            verts.push(AdornVertex { pos: n, normal: n });
        }
    }
    let stride = SPHERE_LON_SEGS + 1;
    for lat in 0..SPHERE_LAT_SEGS {
        for lon in 0..SPHERE_LON_SEGS {
            let a = lat * stride + lon;
            let b = a + 1;
            let c = a + stride;
            let d = c + 1;
            idxs.extend_from_slice(&[a, b, c, b, d, c]);
        }
    }
    (verts, idxs)
}

/// Unit cylinder along X in `[-1, +1]`, radius `1.0`, `RADIAL_SEGS` segments.
fn build_cylinder_mesh() -> (Vec<AdornVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    for i in 0..=RADIAL_SEGS {
        let a = (i as f32 / RADIAL_SEGS as f32) * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        let n = [0.0, c, s];
        verts.push(AdornVertex { pos: [-1.0, c, s], normal: n });
        verts.push(AdornVertex { pos: [1.0, c, s], normal: n });
    }
    for i in 0..RADIAL_SEGS {
        let b = i * 2;
        idxs.extend_from_slice(&[b, b + 2, b + 1, b + 1, b + 2, b + 3]);
    }
    // End caps
    for &(x, nx) in &[(-1.0_f32, -1.0_f32), (1.0_f32, 1.0_f32)] {
        let center = verts.len() as u32;
        verts.push(AdornVertex { pos: [x, 0.0, 0.0], normal: [nx, 0.0, 0.0] });
        let ring = verts.len() as u32;
        for i in 0..RADIAL_SEGS {
            let a = (i as f32 / RADIAL_SEGS as f32) * std::f32::consts::TAU;
            let (s, c) = a.sin_cos();
            verts.push(AdornVertex { pos: [x, c, s], normal: [nx, 0.0, 0.0] });
        }
        for i in 0..RADIAL_SEGS {
            let next = (i + 1) % RADIAL_SEGS;
            if nx > 0.0 {
                idxs.extend_from_slice(&[center, ring + i, ring + next]);
            } else {
                idxs.extend_from_slice(&[center, ring + next, ring + i]);
            }
        }
    }
    (verts, idxs)
}

/// Unit cone along X from base `x = 0` (radius `1.0`) to tip `x = 1`, `RADIAL_SEGS` segments.
fn build_cone_mesh() -> (Vec<AdornVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut idxs = Vec::new();
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    for i in 0..=RADIAL_SEGS {
        let a = (i as f32 / RADIAL_SEGS as f32) * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        let n = [inv_sqrt2, c * inv_sqrt2, s * inv_sqrt2];
        verts.push(AdornVertex { pos: [0.0, c, s], normal: n });
        verts.push(AdornVertex { pos: [1.0, 0.0, 0.0], normal: n });
    }
    for i in 0..RADIAL_SEGS {
        let b = i * 2;
        idxs.extend_from_slice(&[b, b + 2, b + 1]);
    }
    // Base cap at x = 0 facing -X
    let center = verts.len() as u32;
    verts.push(AdornVertex { pos: [0.0, 0.0, 0.0], normal: [-1.0, 0.0, 0.0] });
    let ring = verts.len() as u32;
    for i in 0..RADIAL_SEGS {
        let a = (i as f32 / RADIAL_SEGS as f32) * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        verts.push(AdornVertex { pos: [0.0, c, s], normal: [-1.0, 0.0, 0.0] });
    }
    for i in 0..RADIAL_SEGS {
        let next = (i + 1) % RADIAL_SEGS;
        idxs.extend_from_slice(&[center, ring + next, ring + i]);
    }
    (verts, idxs)
}

/// Unit box spanning `[-0.5, +0.5]` on each axis, outward CCW faces.
fn build_box_mesh() -> (Vec<AdornVertex>, Vec<u32>) {
    let mut verts = Vec::with_capacity(24);
    let mut idxs = Vec::with_capacity(36);
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        ([1.0, 0.0, 0.0], [[0.5, -0.5, 0.5], [0.5, -0.5, -0.5], [0.5, 0.5, -0.5], [0.5, 0.5, 0.5]]),
        ([-1.0, 0.0, 0.0], [[-0.5, -0.5, -0.5], [-0.5, -0.5, 0.5], [-0.5, 0.5, 0.5], [-0.5, 0.5, -0.5]]),
        ([0.0, 1.0, 0.0], [[-0.5, 0.5, 0.5], [0.5, 0.5, 0.5], [0.5, 0.5, -0.5], [-0.5, 0.5, -0.5]]),
        ([0.0, -1.0, 0.0], [[-0.5, -0.5, -0.5], [0.5, -0.5, -0.5], [0.5, -0.5, 0.5], [-0.5, -0.5, 0.5]]),
        ([0.0, 0.0, 1.0], [[-0.5, -0.5, 0.5], [0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [-0.5, 0.5, 0.5]]),
        ([0.0, 0.0, -1.0], [[0.5, -0.5, -0.5], [-0.5, -0.5, -0.5], [-0.5, 0.5, -0.5], [0.5, 0.5, -0.5]]),
    ];
    for (n, q) in faces {
        let base = verts.len() as u32;
        for p in q {
            verts.push(AdornVertex { pos: p, normal: n });
        }
        idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    (verts, idxs)
}

/// Unit 4-sided pyramid: square base at `z = 0` (`x, y in [-0.5, 0.5]`), apex at `(0, 0, -1)`,
/// matching Roblox's `PyramidHandleAdornment` local orientation.
fn build_pyramid_mesh() -> (Vec<AdornVertex>, Vec<u32>) {
    let mut verts = Vec::with_capacity(16);
    let mut idxs = Vec::with_capacity(18);
    let b0 = Vec3::new(-0.5, -0.5, 0.0);
    let b1 = Vec3::new(0.5, -0.5, 0.0);
    let b2 = Vec3::new(0.5, 0.5, 0.0);
    let b3 = Vec3::new(-0.5, 0.5, 0.0);
    let apex = Vec3::new(0.0, 0.0, -1.0);
    // 4 triangular sides (CCW outward)
    for (p0, p1) in [(b0, b1), (b1, b2), (b2, b3), (b3, b0)] {
        let n = (apex - p0).cross(p1 - p0).normalize_or(Vec3::NEG_Z).to_array();
        let base = verts.len() as u32;
        verts.push(AdornVertex { pos: p0.to_array(), normal: n });
        verts.push(AdornVertex { pos: apex.to_array(), normal: n });
        verts.push(AdornVertex { pos: p1.to_array(), normal: n });
        idxs.extend_from_slice(&[base, base + 1, base + 2]);
    }
    // Base cap facing +Z (CCW outward when viewed from +Z: b0 -> b3 -> b2 -> b1 -> wait: (b1-b0)x(b2-b0) = (+X)x(+Y) = +Z!)
    let base = verts.len() as u32;
    let bn = [0.0, 0.0, 1.0];
    for p in [b0, b1, b2, b3] {
        verts.push(AdornVertex { pos: p.to_array(), normal: bn });
    }
    idxs.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    (verts, idxs)
}

fn upload_mesh(device: &wgpu::Device, queue: &wgpu::Queue, label: &str, verts: &[AdornVertex], idxs: &[u32]) -> GpuMesh {
    let vb = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of_val(verts) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vb, 0, bytemuck::cast_slice(verts));
    let ib = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: std::mem::size_of_val(idxs) as u64,
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&ib, 0, bytemuck::cast_slice(idxs));
    GpuMesh { vb, ib, indices: idxs.len() as u32 }
}

const SHADER_BODY: &str = r#"
struct Params {
    view_proj: mat4x4<f32>,
    light_dir: vec4<f32>,
    cam_pos: vec4<f32>,
};
@group(0) @binding(0) var<uniform> p: Params;

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) r0: vec4<f32>,
    @location(3) r1: vec4<f32>,
    @location(4) r2: vec4<f32>,
    @location(5) scale: vec4<f32>,
    @location(6) color: vec4<f32>,
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) always_on_top: f32,
};

@vertex
fn vs_main(v: VIn) -> VOut {
    let l = v.pos * v.scale.xyz;
    let origin = vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
    let rel = (origin - p.cam_pos.xyz) + (v.r0.xyz * l.x + v.r1.xyz * l.y + v.r2.xyz * l.z);
    let inv_s = vec3<f32>(1.0 / max(v.scale.x, 1e-5), 1.0 / max(v.scale.y, 1e-5), 1.0 / max(v.scale.z, 1e-5));
    let ln = v.normal * inv_s;
    let wn = normalize(v.r0.xyz * ln.x + v.r1.xyz * ln.y + v.r2.xyz * ln.z);
    var out: VOut;
    out.clip = p.view_proj * vec4<f32>(rel, 1.0);
    out.normal = wn;
    out.color = v.color;
    // scale.w: 1 = alwaysOnTop, 0 = depth-tested against the scene.
    out.always_on_top = v.scale.w;
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    if in.always_on_top < 0.5 {
        let px = vec2<i32>(in.clip.xy);
        let scene_d = sample_depth(px);
        if in.clip.z < scene_d {
            discard;
        }
    }
    let n = normalize(in.normal);
    let ndl = max(dot(n, p.light_dir.xyz), 0.0);
    let shade = 0.55 + 0.45 * ndl;
    return vec4<f32>(in.color.rgb * shade, in.color.a);
}
"#;

const DEPTH_MSAA: &str = r#"
@group(0) @binding(1) var depth_tex: texture_depth_multisampled_2d;
fn sample_depth(px: vec2<i32>) -> f32 {
    return textureLoad(depth_tex, px, 0);
}
"#;

const DEPTH_SINGLE: &str = r#"
@group(0) @binding(1) var depth_tex: texture_depth_2d;
fn sample_depth(px: vec2<i32>) -> f32 {
    return textureLoad(depth_tex, px, 0);
}
"#;

pub struct AdornPass {
    pipe: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    params: wgpu::Buffer,
    insts: wgpu::Buffer,
    inst_cap: usize,
    sphere: GpuMesh,
    cylinder: GpuMesh,
    cone: GpuMesh,
    box_mesh: GpuMesh,
    pyramid: GpuMesh,
}

impl AdornPass {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, display: wgpu::TextureFormat, samples: u32) -> Self {
        let src = format!("{}{}", if samples > 1 { DEPTH_MSAA } else { DEPTH_SINGLE }, SHADER_BODY);
        let src = crate::gpu_caps::shader_for(device, &src);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("adorn3d"),
            source: wgpu::ShaderSource::Wgsl(src.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("adorn3d"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: crate::gpu_caps::depth_sample_type(device),
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: samples > 1,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("adorn3d"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let vbuf = [
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<AdornVertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3],
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<AdornInst>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    2 => Float32x4,
                    3 => Float32x4,
                    4 => Float32x4,
                    5 => Float32x4,
                    6 => Float32x4,
                ],
            }),
        ];
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("adorn3d"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &vbuf,
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: display,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("adorn3d params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let inst_cap = 64;
        let insts = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("adorn3d insts"),
            size: (inst_cap * std::mem::size_of::<AdornInst>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (sv, si) = build_sphere_mesh();
        let (cv, ci) = build_cylinder_mesh();
        let (kv, ki) = build_cone_mesh();
        let (bv, bi) = build_box_mesh();
        let (pv, pi) = build_pyramid_mesh();
        Self {
            pipe,
            layout,
            params,
            insts,
            inst_cap,
            sphere: upload_mesh(device, queue, "adorn sphere", &sv, &si),
            cylinder: upload_mesh(device, queue, "adorn cylinder", &cv, &ci),
            cone: upload_mesh(device, queue, "adorn cone", &kv, &ki),
            box_mesh: upload_mesh(device, queue, "adorn box", &bv, &bi),
            pyramid: upload_mesh(device, queue, "adorn pyramid", &pv, &pi),
        }
    }

    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        depth_view: &wgpu::TextureView,
        display_view: &wgpu::TextureView,
        view_proj: Mat4,
        cam_pos: Vec3,
        list: &[AdornDraw],
    ) {
        if list.is_empty() {
            return;
        }
        if list.len() > self.inst_cap {
            self.inst_cap = list.len().next_power_of_two();
            let old = std::mem::replace(
                &mut self.insts,
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("adorn3d insts"),
                    size: (self.inst_cap * std::mem::size_of::<AdornInst>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            );
            #[cfg(target_arch = "wasm32")]
            old.destroy();
            #[cfg(not(target_arch = "wasm32"))]
            drop(old);
        }
        let light = Vec3::new(0.4, 0.8, 0.5).normalize();
        let params = Params {
            view_proj: view_proj.to_cols_array_2d(),
            light_dir: [light.x, light.y, light.z, 0.0],
            cam_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 0.0],
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));

        let inst_data: Vec<AdornInst> = list
            .iter()
            .map(|d| {
                let c0 = d.xf.rot.x_axis;
                let c1 = d.xf.rot.y_axis;
                let c2 = d.xf.rot.z_axis;
                AdornInst {
                    r0: [c0.x, c0.y, c0.z, d.xf.pos.x],
                    r1: [c1.x, c1.y, c1.z, d.xf.pos.y],
                    r2: [c2.x, c2.y, c2.z, d.xf.pos.z],
                    scale: [d.scale.x, d.scale.y, d.scale.z, if d.always_on_top { 1.0 } else { 0.0 }],
                    color: d.color,
                }
            })
            .collect();
        queue.write_buffer(&self.insts, 0, bytemuck::cast_slice(&inst_data));

        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("adorn3d"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth_view) },
            ],
        });

        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("adorn3d") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("adorn3d"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: display_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipe);
            pass.set_bind_group(0, &bg, &[]);
            pass.set_vertex_buffer(1, self.insts.slice(..));
            for (idx, item) in list.iter().enumerate() {
                let mesh = match item.shape {
                    AdornShape::Sphere => &self.sphere,
                    AdornShape::Cylinder => &self.cylinder,
                    AdornShape::Cone => &self.cone,
                    AdornShape::Box => &self.box_mesh,
                    AdornShape::Pyramid => &self.pyramid,
                };
                pass.set_vertex_buffer(0, mesh.vb.slice(..));
                pass.set_index_buffer(mesh.ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.indices, 0, idx as u32..(idx as u32 + 1));
            }
        }
        // (after the frame's own commands, in order: render_thread.rs)
        crate::render_thread::perform(queue, vec![enc], None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collaborator_gizmo_matches_studio_re() {
        let xf = Xform { pos: Vec3::new(10.0, 5.0, -4.0), rot: Mat3::IDENTITY };
        let [cyl, cone, sphere] = collaborator_camera_draws(xf, [1.0, 0.25, 0.5]);

        // Sphere: radius 0.75 at camera origin, alpha 0.25.
        assert_eq!(sphere.shape, AdornShape::Sphere);
        assert!((sphere.xf.pos - xf.pos).length() < 1e-5);
        assert!((sphere.scale - Vec3::splat(0.75)).length() < 1e-5);
        assert!((sphere.color[3] - 0.25).abs() < 1e-6);

        // Arrow spans local z = +1.2 to z = -1.8 (origin (0,0,1.2), dir (0,0,-3.0)).
        let shaft_len = 3.0 / 1.3;
        assert_eq!(cyl.shape, AdornShape::Cylinder);
        let cyl_start = cyl.xf.apply(Vec3::new(-cyl.scale.x, 0.0, 0.0));
        let cyl_end = cyl.xf.apply(Vec3::new(cyl.scale.x, 0.0, 0.0));
        assert!((cyl_start - Vec3::new(10.0, 5.0, -4.0 + 1.2)).length() < 1e-4);
        assert!((cyl_end - Vec3::new(10.0, 5.0, -4.0 + 1.2 - shaft_len)).length() < 1e-4);
        assert!((cyl.scale.y - shaft_len * 0.025).abs() < 1e-5);

        assert_eq!(cone.shape, AdornShape::Cone);
        let cone_tip = cone.xf.apply(Vec3::new(cone.scale.x, 0.0, 0.0));
        assert!((cone.xf.pos - cyl_end).length() < 1e-4);
        assert!((cone_tip - Vec3::new(10.0, 5.0, -4.0 - 1.8)).length() < 1e-4);
        assert!((cone.scale.y - shaft_len * 0.075).abs() < 1e-5);
    }

    #[test]
    fn attachment_gizmo_sphere_and_axis_arrows() {
        // Rotated so the world axes and the attachment's axes differ.
        let rot = Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let xf = Xform { pos: Vec3::new(3.0, 4.0, 5.0), rot };
        let [axis_shaft, axis_head, secondary_shaft, secondary_head, sphere] = attachment_gizmo_draws(xf);

        // The sphere sits at the attachment, green and on top of everything.
        assert_eq!(sphere.shape, AdornShape::Sphere);
        assert!((sphere.xf.pos - xf.pos).length() < 1e-6);
        assert!((sphere.scale - Vec3::splat(ATTACHMENT_SPHERE_RADIUS)).length() < 1e-6);
        assert_eq!(sphere.color, [0.0, 1.0, 0.0, ATTACHMENT_GIZMO_ALPHA]);
        assert!(sphere.always_on_top);

        // The Axis arrow points along the attachment's X axis, yellow.
        let r = ATTACHMENT_SPHERE_RADIUS;
        for d in [axis_shaft, axis_head] {
            assert!(d.always_on_top);
            assert_eq!(d.color, [1.0, 1.0, 0.0, ATTACHMENT_GIZMO_ALPHA]);
        }
        assert_eq!(axis_shaft.shape, AdornShape::Cylinder);
        let shaft_start = axis_shaft.xf.apply(Vec3::new(-axis_shaft.scale.x, 0.0, 0.0));
        let shaft_end = axis_shaft.xf.apply(Vec3::new(axis_shaft.scale.x, 0.0, 0.0));
        let axis = xf.rot.x_axis;
        assert!((shaft_start - (xf.pos - axis * ATTACHMENT_ARROW_TAIL_R * r)).length() < 1e-4);
        assert!((shaft_end - (xf.pos + axis * (ATTACHMENT_ARROW_TIP_R - ATTACHMENT_ARROW_HEAD_LEN_R) * r)).length() < 1e-4);
        assert_eq!(axis_head.shape, AdornShape::Cone);
        let tip = axis_head.xf.apply(Vec3::new(axis_head.scale.x, 0.0, 0.0));
        assert!((tip - (xf.pos + axis * ATTACHMENT_ARROW_TIP_R * r)).length() < 1e-4);

        // The SecondaryAxis arrow is orange and points along the Y axis.
        for d in [secondary_shaft, secondary_head] {
            assert_eq!(d.color, [1.0, 0.5, 0.0, ATTACHMENT_GIZMO_ALPHA]);
        }
        let secondary = xf.rot.y_axis;
        assert!((secondary_shaft.xf.rot.x_axis - secondary).length() < 1e-5);
        let tip = secondary_head.xf.apply(Vec3::new(secondary_head.scale.x, 0.0, 0.0));
        assert!((tip - (xf.pos + secondary * ATTACHMENT_ARROW_TIP_R * r)).length() < 1e-4);

        // The sphere is drawn last, over the shafts passing through it.
        assert_eq!(attachment_gizmo_draws(xf)[4].shape, AdornShape::Sphere);
    }

    #[test]
    fn primitive_tessellation_matches_studio_re() {
        let (sv, si) = build_sphere_mesh();
        assert_eq!(sv.len(), ((SPHERE_LAT_SEGS + 1) * (SPHERE_LON_SEGS + 1)) as usize);
        assert_eq!(si.len(), (SPHERE_LAT_SEGS * SPHERE_LON_SEGS * 6) as usize);

        let (cv, ci) = build_cylinder_mesh();
        assert_eq!(ci.len(), (RADIAL_SEGS * 6 + RADIAL_SEGS * 6) as usize);

        let (kv, ki) = build_cone_mesh();
        assert_eq!(ki.len(), (RADIAL_SEGS * 3 + RADIAL_SEGS * 3) as usize);

        for (name, verts, idxs) in [("sphere", &sv, &si), ("cylinder", &cv, &ci), ("cone", &kv, &ki)] {
            for tri in idxs.chunks_exact(3) {
                let p0 = Vec3::from(verts[tri[0] as usize].pos);
                let p1 = Vec3::from(verts[tri[1] as usize].pos);
                let p2 = Vec3::from(verts[tri[2] as usize].pos);
                let cross = (p1 - p0).cross(p2 - p0);
                if cross.length_squared() < 1e-10 {
                    continue;
                }
                let n = Vec3::from(verts[tri[0] as usize].normal)
                    + Vec3::from(verts[tri[1] as usize].normal)
                    + Vec3::from(verts[tri[2] as usize].normal);
                assert!(cross.dot(n) > 0.0, "{name} triangle has inward winding");
            }
        }
    }

    #[test]
    fn brick_color_rgb_resolves_known_and_unknown_codes() {
        // Bright red = 21 -> RGB(196, 40, 28)
        let red = brick_color_rgb(21);
        assert!(red[0] > 0.7 && red[1] < 0.25 && red[2] < 0.2);
        // Medium stone grey = 194 -> fallback for unknown codes too.
        let grey = brick_color_rgb(194);
        assert_eq!(brick_color_rgb(-1), grey);
        assert_eq!(brick_color_rgb(999_999), grey);
    }

    #[test]
    fn bone_and_weld_gizmos_emit_expected_geometry() {
        let xf = Xform { pos: Vec3::new(0.0, 2.0, 0.0), rot: Mat3::IDENTITY };
        let leaf = bone_gizmo_draws(xf, &[], false, false);
        assert_eq!(leaf.len(), 1);
        assert_eq!(leaf[0].shape, AdornShape::Sphere);
        assert!(!leaf[0].always_on_top);

        let selected = bone_gizmo_draws(xf, &[Vec3::new(0.0, 4.0, 0.0)], true, true);
        // 2 cones for child prism + 4 axis arrow draws + 1 joint sphere
        assert_eq!(selected.len(), 7);
        assert!(selected.iter().all(|d| d.always_on_top));
        assert_eq!(selected.last().unwrap().shape, AdornShape::Sphere);

        let weld = weld_gizmo_draws(Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0), true, false, true);
        assert_eq!(weld.len(), 4);
        assert!(weld[0].color[1] > 0.8);

        let rigid = weld_gizmo_draws(Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0), false, true, false);
        assert_eq!(rigid.len(), 5);
        assert!((rigid[0].color[0] - 0.55).abs() < 1e-4);
    }

    #[test]
    fn constraint_gizmos_cover_all_constraint_classes() {
        let xf0 = Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY };
        let xf1 = Xform { pos: Vec3::new(3.0, 1.0, 0.5), rot: Mat3::from_rotation_y(0.4) };
        let params = ConstraintVizParams {
            enabled: true,
            visible: false,
            limits_enabled: true,
            lower_limit: -30.0,
            upper_limit: 45.0,
            twist_limits_enabled: true,
            actuator_type: 1,
            angular_actuator_type: 2,
            inclination_angle: 20.0,
            rotation_axis_visible: true,
            vector: Vec3::new(0.0, 5000.0, 0.0),
            target_pos: Some(Vec3::new(2.0, 3.0, 0.0)),
            magnitude: 25.0,
            ..Default::default()
        };
        let classes = [
            "HingeConstraint",
            "BallSocketConstraint",
            "PrismaticConstraint",
            "SlidingBallConstraint",
            "CylindricalConstraint",
            "UniversalConstraint",
            "PlaneConstraint",
            "Plane",
            "RodConstraint",
            "RopeConstraint",
            "SpringConstraint",
            "TorsionSpringConstraint",
            "RigidConstraint",
            "AnimationConstraint",
            "NoCollisionConstraint",
            "AlignPosition",
            "AlignOrientation",
            "LinearVelocity",
            "AngularVelocity",
            "VectorForce",
            "Torque",
            "LineForce",
        ];
        for class in classes {
            let draws = constraint_gizmo_draws(class, xf0, Some(xf1), [0.9, 0.6, 0.2], &params, true, true);
            assert!(!draws.is_empty(), "{class} emitted no draws");
            for d in &draws {
                assert!(d.always_on_top, "{class} ignored on_top");
                assert!(d.xf.pos.is_finite(), "{class} produced non-finite pos");
                assert!(d.scale.is_finite() && d.scale.min_element() > 0.0, "{class} bad scale {:?}", d.scale);
                assert!(d.scale.max_element() <= 55.0, "{class} blew up scale {:?}", d.scale);
            }
        }
    }
}
