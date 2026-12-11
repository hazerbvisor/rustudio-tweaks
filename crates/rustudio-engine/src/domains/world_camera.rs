//! Camera members (Studio 0.705, measured in an offline Studio):
//! - DiagonalFieldOfView: Studio's own formula, tan(d/2) = tan²(h/2) +
//!   tan²(v/2) (no square root: 70° on 862×675 reads 104.43), and its
//!   inverse when set; MaxAxisFieldOfView is the wider of the vertical and
//!   horizontal angles. A camera that isn't Workspace.CurrentCamera has a
//!   1×1 viewport. Both write FieldOfView.
//! - PanUnits(n): orbits Focus by n × 45° (the yaw snapped to 45° steps),
//!   aiming at Focus with the pitch kept; TiltUnits(n): pitch + n × 10°
//!   snapped to 10° steps, within ±81°, distance to Focus kept; returns
//!   true. GetPanSpeed / GetTiltSpeed are 0; SetCameraPanMode changes
//!   nothing a script can see.
//! - Interpolate(cframe, focus, duration): needs CameraType Scriptable and
//!   a positive duration (Studio's errors); moves CFrame to cframe's
//!   position looking at focus and Focus to focus over `duration`, then
//!   fires InterpolationFinished; a new Interpolate replaces a running one
//!   without firing. (Studio's path curves about the focus and its final
//!   Focus differs; rustudio's is straight.)
//! - ProjectionType / OrthographicMode / OrthographicSize / ViewStretch:
//!   kept and read back (defaults Perspective, Vertical, 35, 1 — 35 as
//!   Instance.new reads in Studio 0.748, doc::constructor_default;
//!   OrthographicSize clamped to [0.001, 100000]). Studio gates them on the
//! feature flag SupportOrthoCameraApi ( asks
//! which refuses anything but Perspective while the flag at
//! is off): an offline Studio has it off and ignores
//!   the writes; with it on (as live Roblox) the camera renders
//!   orthographic — rustudio behaves as the flag-on Studio: camera.rs
//!   (projection, rays), render.rs (no sky), library.luau (rays / points).

use std::collections::{HashMap, HashSet};
use std::f32::consts::PI;

use glam::{Mat3, Quat, Vec2, Vec3};
use mlua::{Lua, MultiValue, Value};
use rbx_dom_weak::types::{Ref, Variant};

use super::util::*;
use crate::ltypes::*;
use crate::runtime::*;
use rustudio_core::math::Xform;

struct Interp {
    from: Xform,
    to: Xform,
    focus_from: Xform,
    focus_to: Xform,
    t: f64,
    dur: f64,
}

/// Per-document camera runtime state (adapted from roblox-engine-emulator
/// world/camera.rs, world/camera_fov.rs, world/camera_moves.rs). Kept in
/// each VM's app data: in Play the server and the client step on one
/// thread, so a thread-wide slot was reset by the other side every frame.
#[derive(Default)]
struct CamState {
    doc_id: u64,
    start_cam: Option<Ref>,
    screened: HashSet<Ref>,
    near_01: HashSet<Ref>,
    /// (FieldOfView float32 bits, exact radians in float32)
    radians: HashMap<Ref, (u32, f32)>,
    rolls: HashMap<Ref, f32>,
    interp: HashMap<Ref, Interp>,
}

fn with_cams<R>(lua: &Lua, f: impl FnOnce(&mut CamState) -> R) -> mlua::Result<R> {
    let (doc_id, cur_cam) = {
        let w = world(lua)?;
        let d = w.d();
        let cur = d.workspace().and_then(|ws| refp(d, ws, "CurrentCamera"));
        (d.id, cur)
    };
    if lua.app_data_ref::<CamState>().is_none() {
        lua.set_app_data(CamState { doc_id, start_cam: cur_cam, ..Default::default() });
    }
    let mut st = lua.app_data_mut::<CamState>().expect("CamState");
    if st.doc_id != doc_id {
        *st = CamState {
            doc_id,
            start_cam: cur_cam,
            ..Default::default()
        };
    } else if st.start_cam.is_none() && cur_cam.is_some() {
        st.start_cam = cur_cam;
    }
    Ok(f(&mut st))
}

fn has_screen(lua: &Lua, cam: Ref) -> mlua::Result<bool> {
    if world(lua)?.side == Side::Server {
        return Ok(false);
    }
    with_cams(lua, |st| st.start_cam == Some(cam) || st.screened.contains(&cam))
}

fn near_plane(lua: &Lua, cam: Ref) -> mlua::Result<f32> {
    if world(lua)?.side == Side::Server {
        return Ok(0.5);
    }
    let is_01 = with_cams(lua, |st| st.start_cam == Some(cam) || st.near_01.contains(&cam))?;
    Ok(if is_01 { 0.1 } else { 0.5 })
}

fn viewport_raw(lua: &Lua, cam: Ref) -> mlua::Result<(f32, f32)> {
    if !has_screen(lua, cam)? {
        return Ok((1.0, 1.0));
    }
    let v = world(lua)?.input.view_size;
    if v[0] > 0.0 && v[1] > 0.0 {
        Ok((v[0], v[1]))
    } else {
        Ok((1265.0, 836.0))
    }
}

fn viewport_whole(lua: &Lua, cam: Ref) -> mlua::Result<(f32, f32)> {
    let (w, h) = viewport_raw(lua, cam)?;
    Ok((w.round().max(1.0), h.round().max(1.0)))
}

fn fov_radians(lua: &Lua, cam: Ref) -> mlua::Result<f32> {
    let degrees = f32p(world(lua)?.d(), cam, "FieldOfView", 70.0);
    let bits = degrees.to_bits();
    with_cams(lua, |st| match st.radians.get(&cam) {
        Some(&(b, r)) if b == bits => r,
        _ => degrees * PI / 180.0,
    })
}

/// Half the orthographic view's width and height (studs), as the renderer
/// sizes it, or None for a perspective camera.
fn ortho_half(d: &rustudio_core::doc::Document, cam: Ref, (vw, vh): (f32, f32)) -> Option<(f32, f32)> {
    if rustudio_render::scene::enum_u32(d.prop(cam, "ProjectionType")) != Some(1) {
        return None;
    }
    Some(rustudio_render::camera::ortho_half_extents(
        f32p(d, cam, "OrthographicSize", 35.0),
        rustudio_render::scene::enum_u32(d.prop(cam, "OrthographicMode")).unwrap_or(0),
        vw / vh.max(1.0),
        f32p(d, cam, "ViewStretch", 1.0),
    ))
}

fn diagonal_deg(radians: f32, (width, height): (f32, f32)) -> f32 {
    let a = width / height;
    let t = (radians * 0.5).tan();
    (t * t * (1.0 + a * a)).atan() * 2.0 * 180.0 / PI
}

fn max_axis_deg(radians: f32, (width, height): (f32, f32)) -> f32 {
    let t = (radians * 0.5).tan();
    (t * (width / height).max(1.0)).atan() * 2.0 * 180.0 / PI
}

fn write_fov_radians(lua: &Lua, cam: Ref, first_prop: Option<&str>, radians: f32) -> mlua::Result<()> {
    let radians = if radians.is_nan() {
        radians
    } else {
        radians.clamp(PI / 180.0, 120.0 * PI / 180.0)
    };
    if fov_radians(lua, cam)?.to_bits() == radians.to_bits() {
        return Ok(());
    }
    let degrees = radians * 180.0 / PI;
    with_cams(lua, |st| {
        st.radians.insert(cam, (degrees.to_bits(), radians));
    })?;
    if let Some(view) = first_prop {
        notify_prop_in(lua, cam, view);
    }
    store_prop(lua, cam, "FieldOfView", Variant::Float32(degrees))?;
    for view in ["DiagonalFieldOfView", "MaxAxisFieldOfView"] {
        if first_prop != Some(view) {
            notify_prop_in(lua, cam, view);
        }
    }
    Ok(())
}

/// Whether Camera accepts a CFrame write: every position and rotation entry
/// must be finite, and every rotation entry must have |r| < 1.2
/// (adapted from roblox-engine-emulator world/camera.rs).
fn camera_takes(xf: &Xform) -> bool {
    if !(xf.pos.x.is_finite() && xf.pos.y.is_finite() && xf.pos.z.is_finite()) {
        return false;
    }
    let cols = [xf.rot.x_axis, xf.rot.y_axis, xf.rot.z_axis];
    for c in cols {
        for v in [c.x, c.y, c.z] {
            if !v.is_finite() || v.abs() >= 1.2 {
                return false;
            }
        }
    }
    true
}

fn write_camera_cframe(lua: &Lua, cam: Ref, xf: Xform) -> mlua::Result<bool> {
    if !camera_takes(&xf) {
        return Ok(false);
    }
    let new_cf = xf.to_cframe();
    let unchanged = {
        let w = world(lua)?;
        matches!(w.d().prop(cam, "CFrame"), Some(Variant::CFrame(old)) if old == new_cf)
    };
    if unchanged {
        return Ok(false);
    }
    store_prop(lua, cam, "CFrame", Variant::CFrame(new_cf))?;
    notify_prop_in(lua, cam, "CoordinateFrame");
    Ok(true)
}

/// Float32 helpers matching Roblox / G3D lookAt (adapted from
/// roblox-engine-emulator vendor/lune-roblox float32).
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn unit3(v: [f32; 3]) -> [f32; 3] {
    let inv = 1.0 / dot3(v, v).sqrt();
    [v[0] * inv, v[1] * inv, v[2] * inv]
}

fn look_g3d(direction: [f32; 3]) -> Mat3 {
    let look = unit3(direction);
    let mut up = [0.0f32, 1.0, 0.0];
    let mut d = dot3(look, up);
    if d.abs() > 0.99 {
        up = [1.0, 0.0, 0.0];
        d = dot3(look, up);
    }
    let u = unit3([up[0] - look[0] * d, up[1] - look[1] * d, up[2] - look[2] * d]);
    let z = [-look[0], -look[1], -look[2]];
    let c = cross3(z, u);
    let x = unit3([-c[0], -c[1], -c[2]]);
    let y = cross3(z, x);
    Mat3::from_cols(Vec3::from_array(x), Vec3::from_array(y), Vec3::from_array(z))
}

fn int_argument(lua: &Lua, args: &MultiValue, at: usize) -> mlua::Result<i32> {
    let v = arg(args, at);
    let number = match &v {
        Value::Nil => return Err(missing(at)),
        Value::Number(n) => *n,
        Value::Integer(n) => *n as f64,
        Value::Boolean(b) => f64::from(u8::from(*b)),
        Value::String(_) => match lua.coerce_number(v.clone())? {
            Some(n) => n,
            None => return Err(rt_err("Unable to cast string to int")),
        },
        other => {
            return Err(rt_err(format!(
                "Unable to cast {} to int",
                crate::runtime::ext::cast_type_name(other)
            )))
        }
    };
    let rounded = number.round();
    Ok(if (-2147483648.0..=2147483647.0).contains(&rounded) {
        rounded as i32
    } else {
        i32::MIN
    })
}

fn float_argument(lua: &Lua, args: &MultiValue, at: usize) -> mlua::Result<f32> {
    let v = arg(args, at);
    match &v {
        Value::Nil => Err(missing(at)),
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

fn cframe_argument(args: &MultiValue, at: usize) -> mlua::Result<Xform> {
    let v = arg(args, at);
    if matches!(v, Value::Nil) {
        return Err(missing(at));
    }
    opt_ud::<LCFrame>(&v).map(|c| c.0).ok_or_else(|| {
        rt_err(format!(
            "Unable to cast {} to CoordinateFrame",
            crate::runtime::ext::cast_type_name(&v)
        ))
    })
}

fn vector3_argument(args: &MultiValue, at: usize) -> mlua::Result<Vec3> {
    let v = arg(args, at);
    if matches!(v, Value::Nil) {
        return Err(missing(at));
    }
    match &v {
        Value::Vector(vec) => Ok(Vec3::new(vec.x(), vec.y(), vec.z())),
        _ => opt_ud::<LVector3>(&v).map(|lv| lv.0).ok_or_else(|| {
            rt_err(format!(
                "Unable to cast {} to Vector3",
                crate::runtime::ext::cast_type_name(&v)
            ))
        }),
    }
}

fn rows_of(rot: &Mat3) -> [[f32; 3]; 3] {
    [
        [rot.x_axis.x, rot.y_axis.x, rot.z_axis.x],
        [rot.x_axis.y, rot.y_axis.y, rot.z_axis.y],
        [rot.x_axis.z, rot.y_axis.z, rot.z_axis.z],
    ]
}

fn mat_vec(rows: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    [dot3(rows[0], v), dot3(rows[1], v), dot3(rows[2], v)]
}

fn orbit(
    lua: &Lua,
    cam: Ref,
    tilting: bool,
    turn: impl Fn(f32, f32) -> (f32, f32),
) -> mlua::Result<bool> {
    let (cf, focus) = {
        let w = world(lua)?;
        let d = w.d();
        (
            xf(d, cam, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }),
            xf(d, cam, "Focus").map(|f| f.pos).unwrap_or(Vec3::ZERO),
        )
    };
    let rows = rows_of(&cf.rot);
    let pos = cf.pos.to_array();
    let foc = focus.to_array();
    // Look as R * (0, 0, -1): 0.0 - x turns -0.0 into +0.0.
    let look = [0.0 - rows[0][2], 0.0 - rows[1][2], 0.0 - rows[2][2]];
    let offset = [pos[0] - foc[0], pos[1] - foc[1], pos[2] - foc[2]];
    let mut distance = dot3(offset, offset).sqrt();
    if distance == 0.0 {
        distance = 1.0;
    }
    let pitch_before = look[1].clamp(-1.0, 1.0).asin();
    let (yaw, pitch) = turn((-look[0]).atan2(-look[2]), pitch_before);
    if tilting && pitch == pitch_before {
        return Ok(false);
    }
    let aimed = look_g3d([-yaw.sin() * pitch.cos(), pitch.sin(), -yaw.cos() * pitch.cos()]);
    let col2 = aimed.z_axis.to_array();
    let new_pos = Vec3::new(
        foc[0] + col2[0] * distance,
        foc[1] + col2[1] * distance,
        foc[2] + col2[2] * distance,
    );
    write_camera_cframe(lua, cam, Xform { pos: new_pos, rot: aimed })?;
    Ok(pitch != pitch_before)
}

fn lua_raw_type_name(v: &Value) -> &'static str {
    match v {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) | Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Table(_) => "table",
        Value::Function(_) => "function",
        Value::Thread(_) => "thread",
        Value::Vector(_) => "vector",
        Value::Buffer(_) => "buffer",
        Value::UserData(_) | Value::LightUserData(_) => "userdata",
        _ => "userdata",
    }
}

pub fn call(lua: &Lua, name: &str, this: Ref, class: &str, args: &MultiValue) -> Option<mlua::Result<MultiValue>> {
    if class != "Camera" {
        return None;
    }
    Some(match name {
        "GetPanSpeed" | "GetTiltSpeed" => one(Value::Number(0.0)),
        "GetRoll" => (|| {
            let r = with_cams(lua, |st| st.rolls.get(&this).copied().unwrap_or(0.0))?;
            one(Value::Number(f64::from(r)))
        })(),
        "SetRoll" => (|| {
            let roll = float_argument(lua, args, 1)?;
            let scriptable = {
                let w = world(lua)?;
                rustudio_render::scene::enum_u32(w.d().prop(this, "CameraType")) == Some(6)
            };
            if scriptable {
                with_cams(lua, |st| {
                    st.rolls.insert(this, roll);
                })?;
            }
            none()
        })(),
        "SetCameraPanMode" => (|| {
            let v = arg(args, 1);
            if matches!(v, Value::Nil) {
                return none();
            }
            let ok = match &v {
                Value::UserData(_) => opt_ud::<LEnumItem>(&v).is_some_and(|e| e.enum_type == "CameraPanMode"),
                Value::String(s) => s.to_str().ok().and_then(|t| LEnumItem::from_name("CameraPanMode", &t)).is_some(),
                Value::Integer(n) => u32::try_from(*n).ok().and_then(|u| LEnumItem::from_value("CameraPanMode", u)).is_some(),
                Value::Number(n) => n.is_finite() && u32::try_from(n.trunc() as i64).ok().and_then(|u| LEnumItem::from_value("CameraPanMode", u)).is_some(),
                _ => false,
            };
            if !ok {
                return Err(rt_err(format!(
                    "Unable to cast {} to CameraPanMode",
                    crate::runtime::ext::cast_type_name(&v)
                )));
            }
            none()
        })(),
        "PanUnits" => (|| {
            let units = int_argument(lua, args, 1)?;
            let step = PI / 4.0;
            orbit(lua, this, false, |yaw, pitch| ((yaw / step).round() * step - units as f32 * step, pitch))?;
            none()
        })(),
        "TiltUnits" => (|| {
            let units = int_argument(lua, args, 1)?;
            let step = PI / 18.0;
            let limit = 81.0 * PI / 180.0;
            let changed = orbit(lua, this, true, |yaw, pitch| {
                (yaw, ((pitch / step).round() * step + units as f32 * step).clamp(-limit, limit))
            })?;
            one(Value::Boolean(changed))
        })(),
        "ZoomToExtents" => (|| {
            // Adapted from roblox-engine-emulator (world/camera_moves.rs):
            // size checked first, then cframe.
            let size = vector3_argument(args, 2)?;
            let center = cframe_argument(args, 1)?;
            let r = rows_of(&center.rot);
            let half = [size.x * 0.5, size.y * 0.5, size.z * 0.5];
            let reach = |row: [f32; 3]| (row[0].abs() * half[0] + row[1].abs() * half[1]) + row[2].abs() * half[2];
            let centre = center.pos.to_array();
            let (mut middle, mut extent) = ([0.0f32; 3], [0.0f32; 3]);
            for axis in 0..3 {
                let bound = reach(r[axis]);
                let (low, high) = (centre[axis] - bound, centre[axis] + bound);
                middle[axis] = (low + high) * 0.5;
                extent[axis] = (high - low) * 0.5;
            }
            let mut radius = dot3(extent, extent).sqrt();
            if radius < 0.5 {
                radius = 0.5;
            }
            let radians = fov_radians(lua, this)?;
            let (width, height) = viewport_whole(lua, this)?;
            let vertical = radians * 0.5;
            let horizontal = ((radians * 0.5).tan() * (width / height)).atan();
            let distance = radius / horizontal.max(vertical).sin();
            let cf = {
                let w = world(lua)?;
                xf(w.d(), this, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY })
            };
            let col2 = cf.rot.z_axis.to_array();
            let new_pos = Vec3::new(
                middle[0] + col2[0] * distance,
                middle[1] + col2[1] * distance,
                middle[2] + col2[2] * distance,
            );
            write_camera_cframe(lua, this, Xform { pos: new_pos, rot: cf.rot })?;
            let focus_xf = Xform { pos: Vec3::from_array(middle), rot: Mat3::IDENTITY };
            store_prop(lua, this, "Focus", Variant::CFrame(focus_xf.to_cframe()))?;
            none()
        })(),
        "GetLargestCutoffDistance" => (|| {
            // Adapted from roblox-engine-emulator (world/camera_moves.rs).
            if args.len() < 2 {
                return Err(missing(1));
            }
            let v = arg(args, 1);
            let Value::Table(tbl) = v else {
                return Err(rt_err(format!("Expected table argument, got {}", lua_raw_type_name(&v))));
            };
            let n = tbl.raw_len();
            let mut ignore = Vec::with_capacity(n);
            for i in 1..=n {
                let item: Value = tbl.raw_get(i)?;
                if matches!(item, Value::Nil) {
                    continue;
                }
                let Some(r) = opt_inst(&item) else {
                    return Err(rt_err("Unable to cast value to Object"));
                };
                ignore.push(r);
            }
            let (cf, focus) = {
                let w = world(lua)?;
                let d = w.d();
                (
                    xf(d, this, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }),
                    xf(d, this, "Focus").map(|f| f.pos).unwrap_or(Vec3::ZERO),
                )
            };
            let rows = rows_of(&cf.rot);
            let near = near_plane(lua, this)?;
            let radians = fov_radians(lua, this)?;
            let (width, height) = viewport_whole(lua, this)?;
            let half_y = near * (radians * 0.5).tan();
            let half_x = half_y * (width / height);
            let position = cf.pos.to_array();
            let points = [(0.0f32, 0.0f32), (1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)].map(|(x, y)| {
                let o = mat_vec(&rows, [x * half_x, y * half_y, -near]);
                [o[0] + position[0], o[1] + position[1], o[2] + position[2]]
            });
            let centre = points[0];
            let foc = focus.to_array();
            let along = [centre[0] - foc[0], centre[1] - foc[1], centre[2] - foc[2]];
            let direction = Vec3::from_array(along);
            let mut largest = 0.0f32;
            for point in points {
                let origin = Vec3::new(
                    foc[0] + (point[0] - centre[0]),
                    foc[1] + (point[1] - centre[1]),
                    foc[2] + (point[2] - centre[2]),
                );
                if let Some(hit_pos) = crate::runtime::ext::camera_cutoff_ray(lua, origin, direction, &ignore)? {
                    let gap = [point[0] - hit_pos.x, point[1] - hit_pos.y, point[2] - hit_pos.z];
                    largest = largest.max(dot3(gap, gap).sqrt());
                }
            }
            one(Value::Number(f64::from(largest)))
        })(),
        "Interpolate" => (|| {
            // Cast last-to-first: duration, focus, endCFrame.
            let dur = float_argument(lua, args, 3)? as f64;
            let focus = cframe_argument(args, 2)?;
            let to = cframe_argument(args, 1)?;
            if dur <= 0.0 {
                return Err(rt_err("Interpolation time must be positive."));
            }
            let (from, focus_from, scriptable) = {
                let w = world(lua)?;
                let d = w.d();
                (
                    xf(d, this, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }),
                    xf(d, this, "Focus").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY }),
                    rustudio_render::scene::enum_u32(d.prop(this, "CameraType")) == Some(6),
                )
            };
            if !scriptable {
                return Err(rt_err("Attempted to use interpolation with a camera mode other than scriptable."));
            }
            let target = if (focus.pos - to.pos).length_squared() > 1e-8 {
                look_at(to.pos, focus.pos, Vec3::Y)
            } else {
                to
            };
            with_cams(lua, |st| {
                st.interp.insert(this, Interp { from, to: target, focus_from, focus_to: focus, t: 0.0, dur });
            })?;
            none()
        })(),
        "WorldToViewportPoint" | "WorldToScreenPoint" => (|| {
            // Adapted from roblox-engine-emulator (world/camera.rs View::project).
            let point = vector3_argument(args, 1)?;
            let (cf, vs, full, off, ortho_half, inset) = {
                let (vw, vh) = viewport_raw(lua, this)?;
                let w = world(lua)?;
                let d = w.d();
                let cf = xf(d, this, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                let dev = w.input.device;
                let (fw, fh, ox, oy) = if dev.simulated {
                    let [sw, sh] = dev.screen_or(w.input.view_size);
                    if sw > 0.0 && (dev.safe[0] != 0.0 || dev.safe[1] != 0.0 || sw != vw || sh != vh) {
                        (sw, sh, dev.safe[0], dev.safe[1])
                    } else {
                        (vw, vh, 0.0, 0.0)
                    }
                } else {
                    (vw, vh, 0.0, 0.0)
                };
                let ortho = ortho_half(d, this, (vw, vh));
                let edit = w.mode == RunMode::Edit;
                let top_inset = if edit || (vw <= 1.0 && vh <= 1.0) { 0.0 } else { 58.0 };
                (cf, (vw, vh), (fw.round().max(1.0), fh.round().max(1.0)), (ox, oy), ortho, top_inset)
            };
            let (vx, vy, depth, visible) = if let Some((ow, oh)) = ortho_half {
                let lp = cf.rot.transpose() * (point - cf.pos);
                let z = -lp.z;
                let x = (lp.x / ow + 1.0) * 0.5 * vs.0;
                let y = (1.0 - lp.y / oh) * 0.5 * vs.1;
                let vis = z > 0.0 && x >= 0.0 && x <= vs.0 && y >= 0.0 && y <= vs.1;
                (x, y, z, vis)
            } else {
                let tan_y = (fov_radians(lua, this)? * 0.5).tan();
                let m = cf.rot;
                let c = cf.pos;
                let rows = [m.x_axis, m.y_axis, m.z_axis];
                let shift = |row: Vec3| -((row.x * c.x + row.y * c.y) + row.z * c.z);
                let f = 1.0 / tan_y;
                let sx = f / (full.0 / full.1);
                let m0 = [sx * rows[0].x, sx * rows[0].y, sx * rows[0].z, sx * shift(rows[0])];
                let m1 = [f * rows[1].x, f * rows[1].y, f * rows[1].z, f * shift(rows[1])];
                let m3 = [-rows[2].x, -rows[2].y, -rows[2].z, -shift(rows[2])];
                let dot = |r: [f32; 4]| ((r[0] * point.x + r[1] * point.y) + r[2] * point.z) + r[3];
                let (cx, cy, cw) = (dot(m0), dot(m1), dot(m3));
                let iw = 1.0 / cw;
                let x = (cx * iw * 0.5 + 0.5) * full.0 - off.0;
                let y = (0.5 - cy * iw * 0.5) * full.1 - off.1;
                let vis = cw > 0.0 && (0.0..=vs.0).contains(&x) && (0.0..=vs.1).contains(&y);
                (x, y, cw, vis)
            };
            let out_y = if name == "WorldToScreenPoint" { vy - inset } else { vy };
            Ok(MultiValue::from_vec(vec![
                Value::Vector(mlua::Vector::new(vx, out_y, depth)),
                Value::Boolean(visible),
            ]))
        })(),
        "ViewportPointToRay" | "ScreenPointToRay" => (|| {
            // Adapted from roblox-engine-emulator (world/camera.rs View::ray).
            // Cast last-to-first: depth (optional), y, x.
            let depth = if args.len() >= 4 && !matches!(arg(args, 3), Value::Nil) {
                float_argument(lua, args, 3)?
            } else {
                0.0
            };
            let y_in = float_argument(lua, args, 2)?;
            let x_in = float_argument(lua, args, 1)?;
            let (cf, vs, full, off, ortho_half, inset) = {
                let (vw, vh) = viewport_raw(lua, this)?;
                let w = world(lua)?;
                let d = w.d();
                let cf = xf(d, this, "CFrame").unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                let dev = w.input.device;
                let (fw, fh, ox, oy) = if dev.simulated {
                    let [sw, sh] = dev.screen_or(w.input.view_size);
                    if sw > 0.0 && (dev.safe[0] != 0.0 || dev.safe[1] != 0.0 || sw != vw || sh != vh) {
                        (sw, sh, dev.safe[0], dev.safe[1])
                    } else {
                        (vw, vh, 0.0, 0.0)
                    }
                } else {
                    (vw, vh, 0.0, 0.0)
                };
                let ortho = ortho_half(d, this, (vw, vh));
                let edit = w.mode == RunMode::Edit;
                let top_inset = if edit || (vw <= 1.0 && vh <= 1.0) { 0.0 } else { 58.0 };
                (cf, (vw, vh), (fw.round().max(1.0), fh.round().max(1.0)), (ox, oy), ortho, top_inset)
            };
            let y = if name == "ScreenPointToRay" { y_in + inset } else { y_in };
            let (origin, direction) = if let Some((ow, oh)) = ortho_half {
                let look = -cf.rot.z_axis;
                let o = cf.pos + cf.rot.x_axis * ((2.0 * x_in / vs.0 - 1.0) * ow) + cf.rot.y_axis * ((1.0 - 2.0 * y / vs.1) * oh);
                (o + look * depth, look)
            } else {
                let tan_y = (fov_radians(lua, this)? * 0.5).tan();
                let near = near_plane(lua, this)?;
                let focal = (full.1 * 0.5) / tan_y;
                let raw = [((x_in + off.0) - full.0 * 0.5) / focal, (full.1 * 0.5 - (y + off.1)) / focal, -1.0f32];
                let len = ((raw[0] * raw[0] + raw[1] * raw[1]) + raw[2] * raw[2]).sqrt();
                let local = [raw[0] / len, raw[1] / len, raw[2] / len];
                let dir = cf.rot * Vec3::from_array(local);
                let along = near / (0.0 - local[2]);
                (cf.pos + dir * (along + depth), dir)
            };
            one(Value::UserData(lua.create_userdata(LRay { origin, direction })?))
        })(),
        _ => return None,
    })
}

pub fn prop_get(lua: &Lua, r: Ref, class: &str, key: &str) -> mlua::Result<Option<Value>> {
    if class != "Camera" {
        return Ok(None);
    }
    Ok(Some(match key {
        "ViewportSize" => {
            let (w, h) = viewport_raw(lua, r)?;
            Value::UserData(lua.create_userdata(LVector2(Vec2::new(w, h)))?)
        }
        "NearPlaneZ" => Value::Number(-f64::from(near_plane(lua, r)?)),
        "DiagonalFieldOfView" => {
            let rad = fov_radians(lua, r)?;
            let vp = viewport_whole(lua, r)?;
            Value::Number(f64::from(diagonal_deg(rad, vp)))
        }
        "MaxAxisFieldOfView" => {
            let rad = fov_radians(lua, r)?;
            let vp = viewport_whole(lua, r)?;
            Value::Number(f64::from(max_axis_deg(rad, vp)))
        }
        "ProjectionType" | "OrthographicMode" => {
            let (ty, def) = if key == "ProjectionType" {
                ("ProjectionType", "Perspective")
            } else {
                ("OrthographicMode", "Vertical")
            };
            match rustudio_render::scene::enum_u32(world(lua)?.d().prop(r, key)).and_then(|v| LEnumItem::from_value(ty, v)) {
                Some(e) => enum_value(lua, e)?,
                None => enum_item(lua, ty, def)?,
            }
        }
        "OrthographicSize" => Value::Number(f32p(world(lua)?.d(), r, key, 35.0) as f64),
        "ViewStretch" => Value::Number(f32p(world(lua)?.d(), r, key, 1.0) as f64),
        _ => return Ok(None),
    }))
}

fn view_written_f32(lua: &Lua, value: &Value) -> mlua::Result<f32> {
    Ok(match value {
        Value::Number(n) => *n as f32,
        Value::Integer(n) => *n as f32,
        Value::String(_) => lua.coerce_number(value.clone())?.unwrap_or(0.0) as f32,
        _ => 0.0,
    })
}

pub fn newindex(lua: &Lua, r: Ref, class: &str, key: &str, value: &Value) -> mlua::Result<bool> {
    if class != "Camera" {
        return Ok(false);
    }
    let number = || {
        crate::ltypes::num(value).map(|n| n as f32).ok_or_else(|| {
            rt_err(format!("Unable to assign property {key}. number expected, got {}", value.type_name()))
        })
    };
    match key {
        "CFrame" | "CoordinateFrame" => {
            let Some(cf) = opt_ud::<LCFrame>(value) else {
                return Err(rt_err(format!(
                    "Unable to assign property {key}. CoordinateFrame expected, got {}",
                    crate::cmeta::type_name(value)
                )));
            };
            write_camera_cframe(lua, r, cf.0)?;
        }
        "Focus" => {
            let Some(cf) = opt_ud::<LCFrame>(value) else {
                return Err(rt_err(format!(
                    "Unable to assign property Focus. CoordinateFrame expected, got {}",
                    crate::cmeta::type_name(value)
                )));
            };
            let next = cf.0.to_cframe();
            let changed = {
                let w = world(lua)?;
                match w.d().prop(r, "Focus") {
                    Some(Variant::CFrame(old)) => {
                        let a = Xform::from_cframe(&old);
                        let b = cf.0;
                        a.pos.x.to_bits() != b.pos.x.to_bits()
                            || a.pos.y.to_bits() != b.pos.y.to_bits()
                            || a.pos.z.to_bits() != b.pos.z.to_bits()
                            || a.rot.to_cols_array().iter().zip(b.rot.to_cols_array()).any(|(x, y)| x.to_bits() != y.to_bits())
                    }
                    _ => true,
                }
            };
            {
                let mut w = world(lua)?;
                if let Some(inst) = w.dm().dom.get_by_ref_mut(r) {
                    inst.properties.insert(rbx_dom_weak::ustr("Focus"), Variant::CFrame(next));
                }
                w.dm().mark_prop(r, rbx_dom_weak::ustr("Focus"));
            }
            if changed {
                notify_prop_in(lua, r, "Focus");
            }
        }
        "FieldOfView" => {
            let d = number()?;
            if !d.is_nan() {
                let clamped = d.clamp(1.0, 120.0);
                write_fov_radians(lua, r, None, clamped * PI / 180.0)?;
            }
        }
        "DiagonalFieldOfView" => {
            let d = view_written_f32(lua, value)?;
            if !d.is_nan() {
                let (width, height) = viewport_whole(lua, r)?;
                let a = width / height;
                let x = (d * PI / 180.0 * 0.5).tan();
                let rad = (x / (1.0 + a * a)).sqrt().atan() * 2.0;
                write_fov_radians(lua, r, Some("DiagonalFieldOfView"), rad)?;
            }
        }
        "MaxAxisFieldOfView" => {
            let m = view_written_f32(lua, value)?;
            if !m.is_nan() {
                let (width, height) = viewport_whole(lua, r)?;
                let x = (m * PI / 180.0 * 0.5).tan();
                let t = if width > height { x * (height / width) } else { x };
                write_fov_radians(lua, r, Some("MaxAxisFieldOfView"), t.atan() * 2.0)?;
            }
        }
        // Studio clamps OrthographicSize to [0.001, 100000].
        "OrthographicSize" => {
            store_prop(lua, r, key, Variant::Float32(number()?.clamp(0.001, 100000.0)))?;
        }
        "ViewStretch" => {
            store_prop(lua, r, key, Variant::Float32(number()?))?;
        }
        "CameraType" => {
            let v = enum_of(value, "CameraType").ok_or_else(|| {
                rt_err(format!("Unable to assign property CameraType. EnumItem expected, got {}", value.type_name()))
            })?;
            if v != 6 {
                with_cams(lua, |st| {
                    st.rolls.remove(&r);
                    st.interp.remove(&r);
                })?;
            }
            store_prop(lua, r, key, Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)))?;
        }
        "CameraSubject" => {
            let target = match value {
                Value::Nil => {
                    let w = world(lua)?;
                    let d = w.d();
                    let is_current = d
                        .workspace()
                        .and_then(|ws| match d.prop(ws, "CurrentCamera") {
                            Some(Variant::Ref(c)) => Some(c),
                            _ => None,
                        })
                        == Some(r);
                    if is_current {
                        let root = d.dom.root_ref();
                        d.find_child(root, "Players")
                            .and_then(|ps| match d.prop(ps, "LocalPlayer") {
                                Some(Variant::Ref(lp)) if d.exists(lp) => Some(lp),
                                _ => None,
                            })
                            .and_then(|lp| match d.prop(lp, "Character") {
                                Some(Variant::Ref(ch)) if d.exists(ch) => Some(ch),
                                _ => None,
                            })
                            .and_then(|ch| d.find_child(ch, "Humanoid"))
                            .unwrap_or(Ref::none())
                    } else {
                        Ref::none()
                    }
                }
                v => opt_inst(v).ok_or_else(|| {
                    rt_err(format!(
                        "Unable to assign property CameraSubject. Object expected, got {}",
                        v.type_name()
                    ))
                })?,
            };
            store_prop(lua, r, key, Variant::Ref(target))?;
        }
        "ProjectionType" | "OrthographicMode" => {
            let v = enum_of(value, key).ok_or_else(|| {
                rt_err(format!("Unable to assign property {key}. EnumItem expected, got {}", value.type_name()))
            })?;
            store_prop(lua, r, key, Variant::Enum(rbx_dom_weak::types::Enum::from_u32(v)))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn write_acts(class: &str, key: &str) -> bool {
    // The bundled PlayerModule consumes CameraOffset in both humanoid follow paths.
    (class == "Humanoid" && key == "CameraOffset")
        || (class == "Camera" && matches!(key, "CameraSubject" | "DiagonalFieldOfView" | "MaxAxisFieldOfView" | "FieldOfView" | "CFrame" | "CoordinateFrame"))
}

/// Drops the state of cameras `Runtime::collect` freed (a script making a
/// Camera per ViewportFrame frame would otherwise grow these maps all run).
pub fn forget_collected(lua: &Lua, freed: &[Ref]) {
    let Some(mut st) = lua.app_data_mut::<CamState>() else { return };
    for r in freed {
        st.screened.remove(r);
        st.near_01.remove(r);
        st.radians.remove(r);
        st.rolls.remove(r);
        st.interp.remove(r);
    }
}

pub fn step(lua: &Lua, dt: f64) -> mlua::Result<()> {
    replenish_camera(lua)?;
    // Admit newly parented parts into QueryCache on tree changes so they enter
    // GetLargestCutoffDistance on the next frame without updating the spatial
    // grid for CFrame-only frames when no spatial query is running.
    crate::runtime::ext::warm_cutoff_queries(lua);
    let cur_cam = {
        let w = match world(lua) {
            Ok(w) => w,
            Err(_) => return Ok(()),
        };
        if w.side == Side::Server {
            None
        } else {
            w.d().workspace().and_then(|ws| refp(w.d(), ws, "CurrentCamera"))
        }
    };
    if let Some(cam) = cur_cam {
        let (added_screen, added_near) = with_cams(lua, |st| {
            let s = st.start_cam != Some(cam) && st.screened.insert(cam);
            let n = st.start_cam != Some(cam) && st.near_01.insert(cam);
            (s, n)
        })?;
        if added_screen {
            notify_prop_in(lua, cam, "ViewportSize");
        }
        if added_near {
            notify_prop_in(lua, cam, "NearPlaneZ");
        }
    }
    let mut moves: Vec<(Ref, Xform, Xform, bool)> = Vec::new();
    with_cams(lua, |st| {
        st.interp.retain(|cam, it| {
            it.t += dt;
            let k = (it.t / it.dur).min(1.0) as f32;
            let qa = Quat::from_mat3(&it.from.rot).normalize();
            let qb = Quat::from_mat3(&it.to.rot).normalize();
            let cf = Xform { pos: it.from.pos.lerp(it.to.pos, k), rot: Mat3::from_quat(qa.slerp(qb, k)) };
            let focus = Xform { pos: it.focus_from.pos.lerp(it.focus_to.pos, k), rot: it.focus_to.rot };
            let done = k >= 1.0;
            moves.push((*cam, cf, focus, done));
            !done
        });
    })?;
    for (cam, cf, focus, done) in moves {
        if !world(lua)?.d().exists(cam) {
            continue;
        }
        write_camera_cframe(lua, cam, cf)?;
        store_prop(lua, cam, "Focus", Variant::CFrame(focus.to_cframe()))?;
        if done {
            world(lua)?.fire(cam, "InterpolationFinished", vec![]);
        }
    }
    Ok(())
}

fn replenish_camera(lua: &Lua) -> mlua::Result<()> {
    let (ws, cam, made) = {
        let mut w = world(lua)?;
        let d = w.dm();
        let Some(ws) = d.workspace() else { return Ok(()) };
        let Some((cam, made)) = d.replenish_camera() else { return Ok(()) };
        if made {
            d.mark_tree(cam);
        }
        d.mark_prop(ws, rbx_dom_weak::ustr("CurrentCamera"));
        (ws, cam, made)
    };
    if made {
        fire_parent_signals(lua, cam, Ref::none(), ws, vec![cam])?;
    }
    notify_prop_in(lua, ws, "CurrentCamera");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_core::doc::Document;

    #[test]
    fn api_tail_camera_offset_feeds_the_camera_script() {
        assert!(super::write_acts("Humanoid", "CameraOffset"));
        let runtime = Runtime::new().unwrap();
        runtime.enter(World::new(Document::new_place(), RunMode::Run));
        runtime.bind_globals().unwrap();
        runtime.lua.load(r#"
            local subject = Instance.new("Humanoid")
            assert(subject.CameraOffset == Vector3.zero)
            subject.CameraOffset = Vector3.new(1, 2, 3)
            assert(subject.CameraOffset == Vector3.new(1, 2, 3))
        "#).exec().unwrap();
        runtime.leave();
    }

    #[test]
    fn camera_subject_nil_resets_to_local_humanoid() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let root = doc.dom.root_ref();
        let ws = doc.workspace().unwrap();
        let players = doc.find_child(root, "Players").unwrap();
        let ch = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Char"));
        let hum = doc.dom.insert(ch, InstanceBuilder::new("Humanoid").with_name("Humanoid"));
        let other = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("Other"));
        let lp = doc.dom.insert(
            players,
            InstanceBuilder::new("Player")
                .with_name("P1")
                .with_property("Character", Variant::Ref(ch)),
        );
        doc.dom.get_by_ref_mut(players).unwrap().properties.insert(ustr("LocalPlayer"), Variant::Ref(lp));
        let cam = doc.dom.insert(
            ws,
            InstanceBuilder::new("Camera")
                .with_name("Camera")
                .with_property("CameraSubject", Variant::Ref(other)),
        );
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(ustr("CurrentCamera"), Variant::Ref(cam));
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        let ok: bool = rt
            .lua
            .load(
                r#"
                local cam = workspace.CurrentCamera
                assert(cam.CameraSubject == workspace.Other)
                cam.CameraSubject = nil
                assert(cam.CameraSubject == workspace.Char.Humanoid, "CurrentCamera nil -> LocalPlayer Humanoid")
                local extra = Instance.new("Camera")
                extra.CameraSubject = workspace.Other
                extra.CameraSubject = nil
                assert(extra.CameraSubject == nil, "non-CurrentCamera nil stays nil")
                return true
                "#,
            )
            .eval()
            .expect("camera subject test");
        assert!(ok && hum.is_some());
    }

    /// A destroyed CurrentCamera is replaced by a new one at the next
    /// Heartbeat; set to nil with a Camera still in Workspace, that one
    /// becomes current again (Studio's `Workspace::replenishCamera`).
    #[test]
    fn a_lost_current_camera_is_replenished_at_heartbeat() {
        let mut doc = Document::new_place();
        doc.ensure_services();
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(doc, RunMode::Play));
        rt.bind_globals().expect("globals");
        rt.lua.load(r#"
            _G.old = workspace.CurrentCamera
            assert(_G.old ~= nil and _G.old.Parent == workspace)
            _G.added = 0
            workspace.ChildAdded:Connect(function(c) if c:IsA("Camera") then _G.added += 1 end end)
            _G.old:Destroy()
        "#).exec().expect("destroy");
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            local cam = workspace.CurrentCamera
            assert(cam ~= nil and cam ~= _G.old, "no new camera")
            assert(cam:IsA("Camera") and cam.Parent == workspace and cam.Name == "Camera")
            assert(_G.added == 1, "ChildAdded " .. _G.added)
            _G.kept = cam
            workspace.CurrentCamera = nil
        "#).exec().expect("set nil");
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            assert(workspace.CurrentCamera == _G.kept, "the Camera child became current again")
            local n = 0
            for _, c in workspace:GetChildren() do
                if c:IsA("Camera") then n += 1 end
            end
            assert(n == 1, "cameras: " .. n)
        "#).exec().expect("kept");
        rt.leave();
    }

    /// Camera:Interpolate and SetRoll keep their state while another
    /// DataModel steps on the same thread, as the server and the client do
    /// in Play. Studio 0.750, Scriptable camera, from a LocalScript:
    /// InterpolationFinished fires once ~0.5 s after the call and CFrame
    /// ends at the target; SetRoll(0.5) still reads 0.5 after 0.5 s.
    #[test]
    fn camera_state_survives_another_datamodel_stepping() {
        let side = |side| {
            let rt = Runtime::new().expect("runtime");
            let mut w = World::new(Document::new_place(), RunMode::Play);
            w.side = side;
            rt.enter(w);
            rt.bind_globals().expect("globals");
            rt
        };
        let server = side(Side::Server);
        let client = side(Side::Client);
        client.lua.load(r#"
            local c = workspace.CurrentCamera
            c.CameraType = Enum.CameraType.Scriptable
            _G.finished = 0
            c.InterpolationFinished:Connect(function() _G.finished += 1 end)
            c:Interpolate(CFrame.new(0, 10, 0), CFrame.new(0, -10, 0), 0.5)
            c:SetRoll(0.5)
        "#).exec().expect("start");
        for _ in 0..45 {
            server.step(1.0 / 60.0);
            client.step(1.0 / 60.0);
        }
        client.lua.load(r#"
            local c = workspace.CurrentCamera
            assert(_G.finished == 1, "InterpolationFinished fired " .. _G.finished .. " times")
            assert((c.CFrame.Position - Vector3.new(0, 10, 0)).Magnitude < 1e-3, "CFrame at " .. tostring(c.CFrame.Position))
            assert(math.abs(c:GetRoll() - 0.5) < 1e-3, "GetRoll " .. c:GetRoll())
        "#).exec().expect("after 0.75 s");
        client.leave();
        server.leave();
    }

    /// A Camera the collector frees leaves nothing in the camera state: its
    /// FieldOfView radians, roll and unfinished Interpolate go with it.
    #[test]
    fn collected_cameras_leave_no_camera_state() {
        let rt = Runtime::new().expect("runtime");
        rt.enter(World::new(Document::new_place(), RunMode::Run));
        rt.bind_globals().expect("globals");
        let cam = opt_inst(&rt.lua.load(r#"
            local c = Instance.new("Camera")
            c.CameraType = Enum.CameraType.Scriptable
            c.FieldOfView = 50
            c:SetRoll(0.5)
            c:Interpolate(CFrame.new(0, 10, 0), CFrame.new(0, -10, 0), 1000)
            return c
        "#).eval::<Value>().expect("camera"))
        .expect("camera ref");
        rt.step(1.0 / 60.0);
        let held = |rt: &Runtime| {
            let st = rt.lua.app_data_ref::<CamState>().expect("camera state");
            [st.radians.contains_key(&cam), st.rolls.contains_key(&cam), st.interp.contains_key(&cam)]
        };
        assert_eq!(held(&rt), [true; 3]);
        rt.lua.gc_collect().unwrap();
        rt.lua.gc_collect().unwrap();
        assert!(rt.collect(&|_| false, 1000).contains(&cam), "camera not freed");
        assert_eq!(held(&rt), [false; 3], "radians, roll, interpolation kept");
        rt.step(1.0 / 60.0);
        rt.leave();
    }

    /// OrthographicMode Diagonal (2) fits OrthographicSize to the view's
    /// diagonal and MaxAxis (3) to its larger side (api-dump enum values,
    /// rustudio-render `ortho_half_extents`), in WorldToViewportPoint and
    /// ViewportPointToRay alike. An offline Studio 0.750 ignores
    /// orthographic writes, so the renderer is the reference here.
    #[test]
    fn orthographic_modes_match_the_renderer() {
        let rt = Runtime::new().expect("runtime");
        let mut w = World::new(Document::new_place(), RunMode::Play);
        w.side = Side::Client;
        rt.enter(w);
        rt.bind_globals().expect("globals");
        rt.step(1.0 / 60.0);
        rt.lua.load(r#"
            local cam = workspace.CurrentCamera
            cam.CameraType = Enum.CameraType.Scriptable
            cam.CFrame = CFrame.new(0, 50, 0)
            cam.ProjectionType = Enum.ProjectionType.Orthographic
            cam.OrthographicSize = 35
            local vs = cam.ViewportSize
            local a = vs.X / vs.Y
            assert(a > 1, "landscape viewport " .. tostring(vs))
            local s = 35 / 2
            local modes = {
                { Enum.OrthographicMode.Vertical, s },
                { Enum.OrthographicMode.Horizontal, s / a },
                { Enum.OrthographicMode.Diagonal, s / math.sqrt(1 + a * a) },
                { Enum.OrthographicMode.MaxAxis, s / a },
            }
            for _, m in modes do
                local mode, h = m[1], m[2]
                cam.OrthographicMode = mode
                local p = cam:WorldToViewportPoint(cam.CFrame * Vector3.new(0, 5, -20))
                local y = (1 - 5 / h) * 0.5 * vs.Y
                assert(math.abs(p.Y - y) < 0.05, mode.Name .. ": WorldToViewportPoint Y " .. p.Y .. ", want " .. y)
                local top = cam.CFrame:PointToObjectSpace(cam:ViewportPointToRay(vs.X / 2, 0).Origin).Y
                assert(math.abs(top - h) < 0.01, mode.Name .. ": ray half-height " .. top .. ", want " .. h)
            end
        "#).exec().expect("orthographic modes");
        rt.leave();
    }
}
