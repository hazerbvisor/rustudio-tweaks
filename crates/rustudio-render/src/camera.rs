//! Editor camera: fly (WASD + right-drag look) and orbit (around a focus point).

use egui::{Pos2, Rect};
use glam::{DVec3, Mat3, Mat4, Vec3};

use rustudio_core::math::Ray;
use rustudio_core::mech;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Fly,
    Orbit,
}

/// Studio Settings > Camera, as the editor passes them in (the settings
/// store lives above the renderer). Defaults are Studio's (mech::CAMERA_*).
#[derive(Debug, Clone, Copy)]
pub struct CameraPrefs {
    /// Camera Speed: fly studs/s (mech::FLY_SPEED at 1.5).
    pub fly_speed: f32,
    /// Camera Shift Speed: the wheel's studs per notch with Shift, and the
    /// fly speed factor with Shift.
    pub shift_speed: f32,
    /// Camera Mouse Wheel Speed: studs per wheel notch.
    pub scroll_speed: f32,
    /// Camera Zoom to Mouse Position.
    pub zoom_to_mouse: bool,
    /// Camera Pan Speed (a factor, default 1).
    pub pan_speed: f32,
    /// Viewport mouse look sensitivity multiplier (default 1).
    pub look_sensitivity: f32,
    /// Invert vertical mouse look in the editor viewport (default false).
    pub invert_y: bool,
}

impl Default for CameraPrefs {
    fn default() -> Self {
        CameraPrefs {
            fly_speed: mech::FLY_SPEED,
            shift_speed: mech::FLY_SHIFT_FACTOR,
            scroll_speed: mech::WHEEL_STEP,
            zoom_to_mouse: mech::WHEEL_ZOOM_TO_MOUSE,
            pan_speed: 1.0,
            look_sensitivity: 1.0,
            invert_y: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Camera {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_deg: f32,
    /// The point orbit mode circles and zoom aims at.
    pub focus: Vec3,
    pub mode: CameraMode,
    /// A game's Camera.CFrame rotation (Play), roll included; used only
    /// while it still looks where yaw / pitch do, so anything that turns
    /// the camera by yaw / pitch drops it. Without it a view straight
    /// down came out turned 180° (pitch −π/2 has cos < 0 in f32).
    pub basis: Option<Mat3>,
    /// A game Camera's orthographic projection (ProjectionType Orthographic):
    /// OrthographicSize and OrthographicMode (0 Vertical, 1 Horizontal,
    /// 2 Diagonal, 3 MaxAxis), and ViewStretch (Studio with
    /// SupportOrthoCameraApi on: checks/parity/world.md).
    pub ortho: Option<(f32, u32)>,
    pub stretch: f32,
    pub view_transition: Option<(glam::Quat, glam::Quat, f32, f32)>,
    /// Optional NDC principal-point shift (`(0, 0)` = viewport center).
    /// Used by floating Split View panels so the camera stays centered on the
    /// unobstructed half of the full-bleed viewport while picking, gizmos, and
    /// GPU rendering remain pixel-perfectly aligned.
    pub ndc_offset: glam::Vec2,
    /// Double-precision backing store for `pos` and `focus` so small deltas
    /// (Shift-fly, 1px pan, slow scroll) never stall below `f32` half-ULP far
    /// from the origin. Automatically resyncs if external code mutates `pos`
    /// or `focus` directly.
    #[doc(hidden)]
    pub pos_d: DVec3,
    #[doc(hidden)]
    pub focus_d: DVec3,
}

impl Default for Camera {
    fn default() -> Self {
        let pos = Vec3::from(mech::START_CAMERA_POS);
        let pitch = mech::START_CAMERA_PITCH_DEG.to_radians();
        let mut c = Camera {
            pos,
            yaw: 0.0,
            pitch,
            fov_deg: mech::FOV_DEG,
            focus: Vec3::ZERO,
            mode: CameraMode::Fly,
            basis: None,
            ortho: None,
            stretch: 1.0,
            view_transition: None,
            ndc_offset: glam::Vec2::ZERO,
            pos_d: pos.as_dvec3(),
            focus_d: DVec3::ZERO,
        };
        let focus_d = c.pos_d + c.forward().as_dvec3() * pos.length() as f64;
        c.set_focus_d(focus_d);
        c
    }
}

impl Camera {
    #[inline]
    fn vec3_bits(v: Vec3) -> [u32; 3] {
        [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
    }

    #[inline]
    pub fn pos_d(&self) -> DVec3 {
        if Self::vec3_bits(self.pos_d.as_vec3()) == Self::vec3_bits(self.pos) {
            self.pos_d
        } else {
            self.pos.as_dvec3()
        }
    }

    #[inline]
    pub fn focus_d(&self) -> DVec3 {
        if Self::vec3_bits(self.focus_d.as_vec3()) == Self::vec3_bits(self.focus) {
            self.focus_d
        } else {
            self.focus.as_dvec3()
        }
    }

    #[inline]
    fn sync_d(&mut self) {
        if Self::vec3_bits(self.pos_d.as_vec3()) != Self::vec3_bits(self.pos) {
            self.pos_d = self.pos.as_dvec3();
        }
        if Self::vec3_bits(self.focus_d.as_vec3()) != Self::vec3_bits(self.focus) {
            self.focus_d = self.focus.as_dvec3();
        }
    }

    #[inline]
    fn set_pos_d(&mut self, p: DVec3) {
        self.pos_d = p;
        self.pos = p.as_vec3();
    }

    #[inline]
    fn set_focus_d(&mut self, f: DVec3) {
        self.focus_d = f;
        self.focus = f.as_vec3();
    }

    /// Snap around the current focus without changing the orbit distance or lens.
    pub fn select_view(&mut self, direction: Vec3) {
        self.sync_d();
        self.view_transition = None;
        let distance = self.pos_d.distance(self.focus_d).max(0.1);
        let back = direction.normalize();
        let up = if back.y.abs() > 0.99 { -Vec3::Z } else { Vec3::Y };
        let right = up.cross(back).normalize();
        self.set_pos_d(self.focus_d + back.as_dvec3() * distance);
        self.set_rotation(Mat3::from_cols(right, back.cross(right), back));
    }

    pub fn animate_view(&mut self, direction: Vec3) {
        self.sync_d();
        let start = glam::Quat::from_mat3(&Mat3::from_cols(self.right(), self.up(), -self.forward()));
        let mut target = self.clone();
        target.select_view(direction);
        let end = glam::Quat::from_mat3(&target.basis.unwrap());
        self.view_transition = Some((start, end, 0.0, self.pos_d.distance(self.focus_d) as f32));
    }

    pub fn advance_view(&mut self, dt: f32) -> bool {
        let Some((start,end,time,distance)) = self.view_transition else {return false};
        self.sync_d();
        let time = (time + dt / 0.2).min(1.0);
        let t = time*time*(3.0-2.0*time);
        let rot = Mat3::from_quat(start.slerp(end,t));
        self.set_rotation(rot);
        self.set_pos_d(self.focus_d + rot.z_axis.as_dvec3() * distance as f64);
        self.view_transition = (time < 1.0).then_some((start,end,time,distance));
        true
    }

    fn forward_yp(&self) -> Vec3 {
        Vec3::new(
            -self.yaw.sin() * self.pitch.cos(),
            self.pitch.sin(),
            -self.yaw.cos() * self.pitch.cos(),
        )
    }

    /// The game camera's rotation while it still agrees with yaw / pitch.
    fn game_basis(&self) -> Option<Mat3> {
        self.basis
            .filter(|b| (-b.z_axis - self.forward_yp()).length() < 1e-3)
    }

    /// Sets the view from a rotation (Camera.CFrame in Play), keeping yaw /
    /// pitch in step for everything that reads them.
    pub fn set_rotation(&mut self, rot: Mat3) {
        let look = -rot.z_axis;
        self.pitch = look.y.clamp(-1.0, 1.0).asin();
        self.yaw = (-look.x).atan2(-look.z);
        self.basis = Some(rot);
    }

    pub fn forward(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => -b.z_axis,
            None => self.forward_yp(),
        }
    }

    pub fn right(&self) -> Vec3 {
        match self.game_basis() {
            Some(b) => b.x_axis,
            None => self.forward().cross(Vec3::Y).normalize_or(Vec3::X),
        }
    }

    pub fn up(&self) -> Vec3 {
        self.right().cross(self.forward())
    }

    pub fn view(&self) -> Mat4 {
        self.view_at(self.pos)
    }

    /// Rotation-only view matrix (camera at the origin): pair with
    /// camera-relative coordinates (`world - cam.pos`) to avoid catastrophic
    /// `f32` cancellation far from the world origin.
    pub fn view_rel(&self) -> Mat4 {
        self.view_at(Vec3::ZERO)
    }

    fn view_at(&self, pos: Vec3) -> Mat4 {
        match self.game_basis() {
            Some(b) => Mat4::look_to_rh(pos, -b.z_axis, b.y_axis),
            None => Mat4::look_to_rh(pos, self.forward(), Vec3::Y),
        }
    }

    /// The inverse of `view_proj` with the camera at the origin, inverted in
    /// f64: what the shader rebuilds view directions from (the sky, ray_dir).
    /// The camera's translation inside an f32 inverse costs the sky its
    /// direction far from the origin: 0.3° of wobble at 1000 studs, 6° at
    /// 20000, so the skybox jittered as the camera moved.
    pub fn inv_view_proj_rel(&self, rect: Rect) -> Mat4 {
        let proj = self.proj(rect.width() / rect.height().max(1.0));
        (proj.as_dmat4() * self.view_at(Vec3::ZERO).as_dmat4())
            .inverse()
            .as_mat4()
    }

    /// Half the orthographic view's width and height (studs), see
    /// [`ortho_half_extents`].
    pub(crate) fn ortho_half(&self, aspect: f32) -> Option<(f32, f32)> {
        let (size, mode) = self.ortho?;
        Some(ortho_half_extents(size, mode, aspect, self.stretch))
    }

    fn apply_ndc_offset(&self, proj: Mat4) -> Mat4 {
        if self.ndc_offset == glam::Vec2::ZERO {
            proj
        } else {
            Mat4::from_translation(Vec3::new(self.ndc_offset.x, self.ndc_offset.y, 0.0)) * proj
        }
    }

    pub fn proj(&self, aspect: f32) -> Mat4 {
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            // The near plane is the camera's own (nothing behind it draws).
            Mat4::orthographic_rh(-w, w, -h, h, 0.0, mech::FAR)
        } else {
            Mat4::perspective_rh(
                self.fov_deg.to_radians(),
                aspect.max(0.01),
                mech::NEAR,
                mech::FAR,
            )
        };
        self.apply_ndc_offset(base)
    }

    pub fn proj_reverse_z(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(0.01);
        let base = if let Some((w, h)) = self.ortho_half(aspect) {
            // Reverse-Z: the camera plane at 1, FAR at 0.
            Mat4::orthographic_rh(-w, w, -h, h, mech::FAR, 0.0)
        } else {
            Mat4::perspective_infinite_reverse_rh(self.fov_deg.to_radians(), aspect, mech::NEAR)
        };
        self.apply_ndc_offset(base)
    }

    pub fn view_proj(&self, rect: Rect) -> Mat4 {
        self.proj(rect.width() / rect.height().max(1.0)) * self.view()
    }

    /// Camera-relative `proj * view_at(ZERO)` (for frustum culling, picking,
    /// outlines, and gizmo projection without world-origin cancellation).
    pub fn view_proj_rel(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        (self.proj(aspect).as_dmat4() * self.view_rel().as_dmat4()).as_mat4()
    }

    /// What the GPU draws with: reverse-Z (near = 1, infinitely far = 0),
    /// which keeps depth precise far away and stops distant flicker.
    pub fn view_proj_reverse_z(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        self.proj_reverse_z(aspect) * self.view()
    }

    /// Camera-relative reverse-Z view-projection (`proj_reverse_z * view_at(ZERO)`):
    /// vertices subtract `cam_pos` before multiplying, keeping clip coordinates
    /// exact even at 1,000,000+ studs from the world origin.
    pub fn view_proj_reverse_z_rel(&self, rect: Rect) -> Mat4 {
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        (self.proj_reverse_z(aspect).as_dmat4() * self.view_rel().as_dmat4()).as_mat4()
    }

    pub fn focus_distance(&self) -> f32 {
        (self.focus_d() - self.pos_d()).length().max(1.0) as f32
    }

    /// Mouse look (fly) or orbit around the focus point. Dragging right turns
    /// the view right; dragging down tilts it down (or up when `invert_y`).
    pub fn rotate(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        self.sync_d();
        let d = mech::LOOK_DEG_PER_PX.to_radians() * prefs.look_sensitivity.max(0.0);
        let y_sign = if prefs.invert_y { -1.0 } else { 1.0 };
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        // forward = (-sin yaw, _, -cos yaw): turning right (toward +right) needs yaw to decrease.
        let raw_yaw = self.yaw - dx * d;
        self.yaw = (raw_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
        self.pitch = (self.pitch - dy * y_sign * d).clamp(-1.55, 1.55);
        let fwd = self.forward().as_dvec3();
        match self.mode {
            CameraMode::Fly => self.set_focus_d(self.pos_d + fwd * dist),
            CameraMode::Orbit => self.set_pos_d(self.focus_d - fwd * dist),
        }
    }

    pub fn orbit(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        let mode = self.mode;
        self.mode = CameraMode::Orbit;
        self.rotate(dx, dy, prefs);
        self.mode = mode;
    }

    /// Pinch/distance zoom around `self.focus`: scales distance to the pivot
    /// without pushing `self.focus` past the target.
    pub fn orbit_zoom(&mut self, zoom_factor: f32) {
        if !zoom_factor.is_finite() || zoom_factor <= 0.0 {
            return;
        }
        self.sync_d();
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        let next = (dist / (zoom_factor.clamp(0.25, 4.0) as f64)).clamp(0.6, 300.0);
        self.set_pos_d(self.focus_d - self.forward().as_dvec3() * next);
    }

    pub fn pan(&mut self, dx: f32, dy: f32, prefs: &CameraPrefs) {
        self.sync_d();
        // Studio Settings > Camera > Pan Speed scales it (default 1).
        let dist = (self.focus_d - self.pos_d).length().max(1.0);
        let k = dist * mech::PAN_FRACTION_PER_PX as f64 * prefs.pan_speed as f64;
        let delta = -self.right().as_dvec3() * (dx as f64 * k) + self.up().as_dvec3() * (dy as f64 * k);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// Wheel zoom while in Orbit mode: adjusts distance to `self.focus`
    /// without moving `self.focus` off the framed target.
    pub fn orbit_wheel(&mut self, notches: f32, shift: bool, prefs: &CameraPrefs) {
        if !notches.is_finite() || notches == 0.0 {
            return;
        }
        self.sync_d();
        let speed = if shift { prefs.shift_speed } else { prefs.scroll_speed } as f64;
        let dist = (self.focus_d - self.pos_d).length().max(0.5);
        let next = if notches > 0.0 {
            let step = (speed * notches as f64).min(dist * 0.5);
            (dist - step).max(0.5)
        } else {
            let step = (speed * (-notches) as f64).min(dist * 0.75 + 2.0);
            (dist + step).min(100_000.0)
        };
        self.set_pos_d(self.focus_d - self.forward().as_dvec3() * next);
    }

    /// Wheel zoom, Studio's rule:
    /// each notch moves the camera and its focus point together by
    /// "Camera Mouse Wheel Speed" (15) studs, or "Camera Shift Speed" (0.2)
    /// with Shift held, along the cursor ray when "Zoom to Mouse Position"
    /// is on, else straight ahead. No slow-down near what's under the cursor:
    /// the camera can pass through it. The view direction stays.
    pub fn zoom_toward(&mut self, dir: Vec3, notches: f32, shift: bool, prefs: &CameraPrefs) {
        self.sync_d();
        // Studio Settings > Camera: Scroll Speed, Shift Speed, Scroll
        // Towards Cursor Position (src/studio_settings.rs, passed in).
        let speed = if shift { prefs.shift_speed } else { prefs.scroll_speed } as f64;
        let dir = if prefs.zoom_to_mouse {
            dir
        } else {
            self.forward()
        };
        let delta = dir.as_dvec3() * (speed * notches as f64);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// WASD/QE movement in camera space; `dir` is (right, up, forward);
    /// `boost` is the acceleration multiplier from holding the keys.
    pub fn fly(&mut self, dir: Vec3, dt: f32, slow: bool, boost: f32, prefs: &CameraPrefs) {
        if dir == Vec3::ZERO {
            return;
        }
        self.sync_d();
        // Studio Settings > Camera > Camera Speed / Shift Speed (passed in).
        let speed = prefs.fly_speed as f64 * boost as f64 * if slow { prefs.shift_speed as f64 } else { 1.0 };
        // Studio (Studio, then Studio): the key vector (A/D x, Q/E
        // y, W/S z) is normalised, then multiplied by all three columns of
        // the camera's rotation (, the look column
        // negated by the sign mask): Q / E go along the
        // camera's own up axis, not the world's.
        let key = dir.normalize_or_zero().as_dvec3();
        let delta = (self.right().as_dvec3() * key.x
            + self.up().as_dvec3() * key.y
            + self.forward().as_dvec3() * key.z)
            * (speed * dt as f64);
        self.set_pos_d(self.pos_d + delta);
        self.set_focus_d(self.focus_d + delta);
    }

    /// Frames a bounding sphere.
    pub fn frame(&mut self, center: Vec3, radius: f32) {
        let dist = (radius.max(1.0) * mech::FOCUS_DISTANCE_FACTOR) as f64
            / ((self.fov_deg as f64).to_radians() * 0.5).tan();
        let c = center.as_dvec3();
        self.set_focus_d(c);
        self.set_pos_d(c - self.forward().as_dvec3() * dist);
    }

    /// Analytical pick ray in camera-basis coordinates — zero 4x4 matrix
    /// inverse and completely immune to world-origin cancellation at any distance.
    pub fn ray(&self, rect: Rect, p: Pos2) -> Ray {
        let w_px = rect.width().max(1.0) as f64;
        let h_px = rect.height().max(1.0) as f64;
        let nx = ((p.x - rect.min.x) as f64 / w_px * 2.0 - 1.0) - self.ndc_offset.x as f64;
        let ny = (1.0 - (p.y - rect.min.y) as f64 / h_px * 2.0) - self.ndc_offset.y as f64;
        let aspect = (w_px / h_px).max(0.01);
        let fwd = self.forward().as_dvec3();
        let right = self.right().as_dvec3();
        let up = self.up().as_dvec3();
        if let Some((ow, oh)) = self.ortho_half(aspect as f32) {
            // Parallel rays from the camera plane.
            let origin = self.pos_d() + right * (nx * ow as f64) + up * (ny * oh as f64);
            return Ray {
                origin: origin.as_vec3(),
                dir: self.forward(),
            };
        }
        let tan_half = ((self.fov_deg as f64).to_radians() * 0.5).tan();
        let dir = (fwd + right * (nx * tan_half * aspect) + up * (ny * tan_half))
            .normalize_or(fwd)
            .as_vec3();
        Ray {
            origin: self.pos,
            dir,
        }
    }

    /// Projects a camera-relative offset (`world - cam.pos`) to screen pixels
    /// without world-origin `f32` cancellation.
    pub fn project_rel(&self, rect: Rect, rel: Vec3) -> Option<Pos2> {
        let clip = self.view_proj_rel(rect) * rel.extend(1.0);
        if clip.w <= 1e-4 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        Some(Pos2::new(
            rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
            rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
        ))
    }

    pub fn project(&self, rect: Rect, world: Vec3) -> Option<Pos2> {
        let rel = (world.as_dvec3() - self.pos_d()).as_vec3();
        self.project_rel(rect, rel)
    }

    /// World units per screen pixel at a point (to keep gizmos a fixed size).
    pub fn world_per_px(&self, rect: Rect, at: Vec3) -> f32 {
        if let Some((_, h)) = self.ortho_half(rect.width() / rect.height().max(1.0)) {
            return 2.0 * h / rect.height().max(1.0);
        }
        let dist = ((at.as_dvec3() - self.pos_d()).dot(self.forward().as_dvec3())).max(0.1) as f32;
        2.0 * dist * (self.fov_deg.to_radians() * 0.5).tan() / rect.height().max(1.0)
    }
}

/// Half an orthographic view's width and height (studs): Studio sizes the
/// height (Vertical), width (Horizontal), diagonal or larger side (MaxAxis)
/// by OrthographicSize; ViewStretch widens it. `mode` is OrthographicMode's
/// api-dump value (0 Vertical, 1 Horizontal, 2 Diagonal, 3 MaxAxis); the
/// engine's Camera:WorldToViewportPoint / ViewportPointToRay use it too.
pub fn ortho_half_extents(size: f32, mode: u32, aspect: f32, stretch: f32) -> (f32, f32) {
    let a = aspect.max(0.01);
    let s = size * 0.5;
    let h = match mode {
        1 => s / a,
        2 => s / (1.0 + a * a).sqrt(),
        3 if a >= 1.0 => s / a,
        _ => s,
    };
    (h * a * stretch.max(1e-3), h)
}

#[cfg(test)]
mod view_selector_tests {
    use super::*;
    #[test]
    fn all_six_views_preserve_focus_distance_and_have_finite_projection() {
        let mut cam = Camera::default();
        cam.focus = Vec3::new(12.0, 8.0, -4.0);
        let focus = cam.focus;
        let distance = cam.pos.distance(focus);
        for direction in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            cam.select_view(direction);
            assert!((cam.forward() + direction).length() < 1e-5);
            assert!((cam.pos.distance(focus) - distance).abs() < 1e-4);
            assert_eq!(cam.focus, focus);
            assert!(cam.view().is_finite());
            assert!(cam.view().transform_point3(focus).truncate().length() < 1e-4);
        }
    }

    #[test]
    fn rotate_and_orbit_respect_sensitivity_and_invert_y() {
        let mut base = Camera::default();
        base.yaw = 0.0;
        base.pitch = 0.0;
        let mut scaled = base.clone();
        let mut inverted = base.clone();

        base.rotate(100.0, 40.0, &CameraPrefs::default());
        scaled.rotate(
            100.0,
            40.0,
            &CameraPrefs { look_sensitivity: 0.25, ..CameraPrefs::default() },
        );
        inverted.rotate(
            100.0,
            40.0,
            &CameraPrefs { look_sensitivity: 0.5, invert_y: true, ..CameraPrefs::default() },
        );

        assert!((scaled.yaw - base.yaw * 0.25).abs() < 1e-5);
        assert!((scaled.pitch - base.pitch * 0.25).abs() < 1e-5);
        assert!((inverted.yaw - base.yaw * 0.5).abs() < 1e-5);
        assert!((inverted.pitch + base.pitch * 0.5).abs() < 1e-5);

        let mut orb = Camera::default();
        orb.yaw = 0.0;
        orb.pitch = 0.0;
        let focus = orb.focus;
        orb.orbit(
            80.0,
            20.0,
            &CameraPrefs { look_sensitivity: 0.1, invert_y: true, ..CameraPrefs::default() },
        );
        assert_eq!(orb.focus, focus);
        assert!((orb.yaw + (80.0 * 0.1 * mech::LOOK_DEG_PER_PX).to_radians()).abs() < 1e-5);
        assert!((orb.pitch - (20.0 * 0.1 * mech::LOOK_DEG_PER_PX).to_radians()).abs() < 1e-5);
    }

    #[test]
    fn far_from_origin_ray_project_fly_and_pan_stay_precise() {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let prefs = CameraPrefs::default();
        for dist in [100_000.0_f32, 1_000_000.0_f32] {
            let mut cam = Camera::default();
            cam.pos = Vec3::new(dist, 50.0, -dist);
            cam.focus = cam.pos + Vec3::new(0.0, 0.0, -20.0);
            cam.yaw = 0.0;
            cam.pitch = 0.0;
            cam.sync_d();

            // Projecting a point 20 studs in front of the camera round-trips through ray().
            let target = cam.pos + Vec3::new(3.5, -2.25, -20.0);
            let px = cam.project(rect, target).expect("projected");
            let ray = cam.ray(rect, px);
            let expected_dir = (target - cam.pos).normalize();
            let dir_err = (ray.dir - expected_dir).length();
            assert!(dir_err < 1e-5, "ray direction error at {dist} studs: {dir_err}");

            // Slow Shift-fly (0.01s * 15% of 60 studs/s = 0.09 studs/frame -> 0.018 at 1/300s)
            // must not stall in f32 rounding over 600 frames.
            let start = cam.pos_d();
            let mut sub_cam = cam.clone();
            let dt = 1.0 / 600.0; // tiny step ~0.015 studs/frame (sub-ULP in f32 at 1M studs!)
            for _ in 0..600 {
                sub_cam.fly(Vec3::new(0.0, 0.0, 1.0), dt, true, 1.0, &prefs);
            }
            let expected_travel = (prefs.fly_speed * prefs.shift_speed) as f64;
            let actual_travel = (sub_cam.pos_d() - start).length();
            assert!(
                (actual_travel - expected_travel).abs() < 1e-3,
                "Shift-fly stalled at {dist} studs: moved {actual_travel}, want {expected_travel}"
            );
        }
    }

    #[test]
    fn orbit_wheel_preserves_focus_and_clamps_distance() {
        let prefs = CameraPrefs::default();
        let mut cam = Camera::default();
        let center = Vec3::new(10.0, 4.0, -6.0);
        cam.frame(center, 2.0);
        cam.mode = CameraMode::Orbit;
        let initial_dist = cam.focus_distance();
        cam.orbit_wheel(1.0, false, &prefs);
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() < initial_dist && cam.focus_distance() >= 0.5);
        for _ in 0..20 {
            cam.orbit_wheel(2.0, false, &prefs);
        }
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() >= 0.5 - 1e-4);
        let near = cam.focus_distance();
        cam.orbit_wheel(-1.0, false, &prefs);
        assert!((cam.focus - center).length() < 1e-4);
        assert!(cam.focus_distance() > near);
    }
}
