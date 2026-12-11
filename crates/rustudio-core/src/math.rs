//! Conversions between Roblox value types and glam, plus ray tests.

use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};

pub fn v3(v: Vector3) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

pub fn rv3(v: Vec3) -> Vector3 {
    Vector3::new(v.x, v.y, v.z)
}

/// A rigid transform: position plus an orthonormal rotation (columns are the
/// part's right, up and back vectors, like Roblox's CFrame).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xform {
    pub pos: Vec3,
    pub rot: Mat3,
}

impl Xform {
    /// A point in this transform's space → world.
    #[inline]
    pub fn apply(&self, p: Vec3) -> Vec3 {
        self.pos + self.rot * p
    }

    /// World point → this transform's local space (`rotᵀ * (p - pos)`).
    /// Subtracts `self.pos` before rotating to avoid world-origin cancellation
    /// at large coordinates (unlike `self.inverse().apply(p)`).
    #[inline]
    pub fn to_local_point(&self, p: Vec3) -> Vec3 {
        self.rot.transpose() * (p - self.pos)
    }

    /// Relative transform `self⁻¹ * other` without world-origin cancellation.
    #[inline]
    pub fn to_local(&self, other: &Xform) -> Xform {
        let rt = self.rot.transpose();
        Xform {
            pos: rt * (other.pos - self.pos),
            rot: rt * other.rot,
        }
    }

    /// Applies a rigid motion that moves `pivot_old` to `pivot_new` with
    /// rotation `rot`, without constructing a world-origin `pivot_new - rot * pivot_old`
    /// offset that suffers catastrophic cancellation far from the origin.
    #[inline]
    pub fn apply_about(&self, pivot_old: Vec3, pivot_new: Vec3, rot: Mat3) -> Xform {
        Xform {
            pos: pivot_new + rot * (self.pos - pivot_old),
            rot: rot * self.rot,
        }
    }

    /// Snaps an axis-aligned rotation matrix whose entries are within `1e-6` of
    /// `0 / ±1` to exact integers, eliminating trig noise (e.g. `cos(90°) = -4.37e-8`).
    #[inline]
    pub fn round_rotation_if_exact(m: Mat3) -> Mat3 {
        let close = |v: Vec3| (v - Vec3::new(v.x.round(), v.y.round(), v.z.round())).abs().max_element() < 1e-6;
        if close(m.x_axis) && close(m.y_axis) && close(m.z_axis) {
            let r = |v: Vec3| Vec3::new(v.x.round(), v.y.round(), v.z.round());
            Mat3::from_cols(r(m.x_axis), r(m.y_axis), r(m.z_axis))
        } else {
            m
        }
    }

    /// The inverse transform (world → this space), in Roblox's float32 order.
    pub fn inverse(&self) -> Xform {
        cf_inv(self)
    }

    pub fn from_cframe(cf: &CFrame) -> Self {
        // rbx_types stores the matrix as rows.
        let m = &cf.orientation;
        let rot = Mat3::from_cols(
            Vec3::new(m.x.x, m.y.x, m.z.x),
            Vec3::new(m.x.y, m.y.y, m.z.y),
            Vec3::new(m.x.z, m.y.z, m.z.z),
        );
        Xform {
            pos: v3(cf.position),
            rot,
        }
    }

    pub fn to_cframe(&self) -> CFrame {
        let (c0, c1, c2) = (self.rot.x_axis, self.rot.y_axis, self.rot.z_axis);
        CFrame::new(
            rv3(self.pos),
            Matrix3::new(
                Vector3::new(c0.x, c1.x, c2.x),
                Vector3::new(c0.y, c1.y, c2.y),
                Vector3::new(c0.z, c1.z, c2.z),
            ),
        )
    }

    /// Orientation in degrees, Roblox order (applied Y, then X, then Z).
    pub fn orientation_deg(&self) -> Vec3 {
        let (x, y, z) = cf32::to_euler("YXZ", &cf32::rot_of(&self.rot));
        let clean = |a: f32| if a == 0.0 { 0.0 } else { a };
        Vec3::new(clean(x.to_degrees()), clean(y.to_degrees()), clean(z.to_degrees()))
    }

    pub fn from_orientation_deg(pos: Vec3, deg: Vec3) -> Self {
        let (sx, cx, sy, cy, sz, cz) = cf32::sines_deg(deg);
        let (a01, a02, a21, a22) = (sy * sx, sy * cx, cy * sx, cy * cx);
        let rot = cf32::mat3_of([
            [cy * cz + a01 * sz, cy * -sz + a01 * cz, a02],
            [cx * sz, cx * cz, -sx],
            [-sy * cz + a21 * sz, -sy * -sz + a21 * cz, a22],
        ]);
        Xform { pos, rot }
    }

    /// Rotation in degrees, Roblox XYZ Euler order (`BasePart.Rotation`, `Attachment.Rotation`).
    pub fn rotation_deg(&self) -> Vec3 {
        let (x, y, z) = cf32::to_euler("XYZ", &cf32::rot_of(&self.rot));
        let clean = |a: f32| if a == 0.0 { 0.0 } else { a };
        Vec3::new(clean(x.to_degrees()), clean(y.to_degrees()), clean(z.to_degrees()))
    }

    pub fn from_rotation_deg(pos: Vec3, deg: Vec3) -> Self {
        let (sx, cx, sy, cy, sz, cz) = cf32::sines_deg(deg);
        let (b10, b20) = (-sx * -sy, cx * -sy);
        let rot = cf32::mat3_of([
            [cy * cz, cy * -sz, sy],
            [b10 * cz + cx * sz, b10 * -sz + cx * cz, -sx * cy],
            [b20 * cz + sx * sz, b20 * -sz + sx * cz, cx * cy],
        ]);
        Xform { pos, rot }
    }

    /// Re-orthonormalises the rotation (drag accumulation drifts slightly).
    pub fn orthonormalized(mut self) -> Self {
        let x = self.rot.x_axis.normalize_or(Vec3::X);
        let y = (self.rot.y_axis - x * x.dot(self.rot.y_axis)).normalize_or(Vec3::Y);
        // Keep a mirrored matrix mirrored (its faces wind the other way).
        let z = x.cross(y)
            * if self.rot.determinant() < 0.0 {
                -1.0
            } else {
                1.0
            };
        self.rot = Mat3::from_cols(x, y, z);
        self
    }
}

#[inline]
pub fn cf_mul(a: &Xform, b: &Xform) -> Xform {
    let ra = cf32::rot_of(&a.rot);
    let rb = cf32::rot_of(&b.rot);
    let rp = cf32::mat_vec(&ra, [b.pos.x, b.pos.y, b.pos.z]);
    Xform {
        pos: Vec3::new(rp[0] + a.pos.x, rp[1] + a.pos.y, rp[2] + a.pos.z),
        rot: cf32::mat3_of(cf32::mat_mul(&ra, &rb)),
    }
}

#[inline]
pub fn cf_inv(a: &Xform) -> Xform {
    let t = cf32::transpose(&cf32::rot_of(&a.rot));
    let p = [a.pos.x, a.pos.y, a.pos.z];
    let pos = [0, 1, 2].map(|i| 0.0 - ((t[i][0] * p[0] + t[i][1] * p[1]) + t[i][2] * p[2]));
    Xform {
        pos: Vec3::from_array(pos),
        rot: cf32::mat3_of(t),
    }
}

/// Roblox single-precision CFrame / rotation arithmetic, matching Roblox's
/// float32 operation order (adapted from roblox-engine-emulator).
pub mod cf32 {
    use super::{Mat3, Vec3, Xform};

    pub type V3 = [f32; 3];
    pub type Rot = [[f32; 3]; 3];
    pub type Quat = [f32; 4];

    pub const IDENTITY: Rot = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    #[inline]
    pub fn rot_of(m: &Mat3) -> Rot {
        let (x, y, z) = (m.x_axis, m.y_axis, m.z_axis);
        [[x.x, y.x, z.x], [x.y, y.y, z.y], [x.z, y.z, z.z]]
    }

    #[inline]
    pub fn mat3_of(r: Rot) -> Mat3 {
        Mat3::from_cols(
            Vec3::new(r[0][0], r[1][0], r[2][0]),
            Vec3::new(r[0][1], r[1][1], r[2][1]),
            Vec3::new(r[0][2], r[1][2], r[2][2]),
        )
    }

    #[inline]
    fn ftz(x: f32) -> f32 {
        if x.abs() < f32::MIN_POSITIVE { 0.0_f32.copysign(x) } else { x }
    }

    #[inline]
    pub fn dot3(a: V3, b: V3) -> f32 {
        ftz(ftz(ftz(a[0] * b[0]) + ftz(a[1] * b[1])) + ftz(a[2] * b[2]))
    }

    #[inline]
    pub fn cross3(a: V3, b: V3) -> V3 {
        [
            ftz(ftz(a[1] * b[2]) - ftz(a[2] * b[1])),
            ftz(ftz(a[2] * b[0]) - ftz(a[0] * b[2])),
            ftz(ftz(a[0] * b[1]) - ftz(a[1] * b[0])),
        ]
    }

    #[inline]
    pub fn unit3(v: V3) -> V3 {
        let k = 1.0 / dot3(v, v).sqrt();
        [v[0] * k, v[1] * k, v[2] * k]
    }

    #[inline]
    pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
        a + (b - a) * t
    }

    #[inline]
    pub fn column(r: &Rot, j: usize) -> V3 {
        [r[0][j], r[1][j], r[2][j]]
    }

    #[inline]
    pub fn from_columns(x: V3, y: V3, z: V3) -> Rot {
        [[x[0], y[0], z[0]], [x[1], y[1], z[1]], [x[2], y[2], z[2]]]
    }

    #[inline]
    pub fn transpose(r: &Rot) -> Rot {
        from_columns(r[0], r[1], r[2])
    }

    #[inline]
    pub fn mat_vec(r: &Rot, v: V3) -> V3 {
        [dot3(r[0], v), dot3(r[1], v), dot3(r[2], v)]
    }

    #[inline]
    pub fn mat_t_vec(r: &Rot, v: V3) -> V3 {
        [dot3(column(r, 0), v), dot3(column(r, 1), v), dot3(column(r, 2), v)]
    }

    #[inline]
    pub fn mat_mul(a: &Rot, b: &Rot) -> Rot {
        let mut out = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = dot3(a[i], column(b, j));
            }
        }
        out
    }

    #[derive(Clone, Copy)]
    enum Term {
        Zero,
        One,
        Value(f32),
    }

    fn elementary(axis: u8, s: f32, c: f32) -> [[Term; 3]; 3] {
        use Term::{One, Value as V, Zero};
        match axis {
            b'X' => [[One, Zero, Zero], [Zero, V(c), V(-s)], [Zero, V(s), V(c)]],
            b'Y' => [[V(c), Zero, V(s)], [Zero, One, Zero], [V(-s), Zero, V(c)]],
            _ => [[V(c), V(-s), Zero], [V(s), V(c), Zero], [Zero, Zero, One]],
        }
    }

    fn term_value(t: Term) -> f32 {
        match t {
            Term::Zero => 0.0,
            Term::One => 1.0,
            Term::Value(v) => v,
        }
    }

    fn sparse_mul(a: &[[Term; 3]; 3], b: &[[Term; 3]; 3]) -> [[Term; 3]; 3] {
        let mut out = [[Term::Zero; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                let mut total: Option<Term> = None;
                for k in 0..3 {
                    let term = match (a[i][k], b[k][j]) {
                        (Term::Zero, _) | (_, Term::Zero) => continue,
                        (p, Term::One) => p,
                        (Term::One, q) => q,
                        (Term::Value(p), Term::Value(q)) => Term::Value(p * q),
                    };
                    total = Some(match total {
                        None => term,
                        Some(sum) => Term::Value(term_value(sum) + term_value(term)),
                    });
                }
                out[i][j] = total.unwrap_or(Term::Zero);
            }
        }
        out
    }

    pub fn from_euler(order: &str, x: f32, y: f32, z: f32) -> Rot {
        let factor = |axis: u8| {
            let angle = match axis {
                b'X' => x,
                b'Y' => y,
                _ => z,
            };
            elementary(axis, angle.sin(), angle.cos())
        };
        let axes = order.as_bytes();
        let product = sparse_mul(&sparse_mul(&factor(axes[0]), &factor(axes[1])), &factor(axes[2]));
        product.map(|row| row.map(term_value))
    }

    pub fn to_euler(order: &str, r: &Rot) -> (f32, f32, f32) {
        let (half, lock) = (std::f64::consts::FRAC_PI_2 as f32, 0.9999996_f32);
        match order {
            "XYZ" => {
                let m = r[0][2];
                if m < lock {
                    if m > -lock {
                        ((-r[1][2]).atan2(r[2][2]), m.asin(), (-r[0][1]).atan2(r[0][0]))
                    } else {
                        (-r[1][0].atan2(r[1][1]), -half, 0.0)
                    }
                } else {
                    (r[1][0].atan2(r[1][1]), half, 0.0)
                }
            }
            "YXZ" => {
                let m = r[1][2];
                if m < lock {
                    if m > -lock {
                        ((-m).asin(), r[0][2].atan2(r[2][2]), r[1][0].atan2(r[1][1]))
                    } else {
                        (half, r[0][1].atan2(r[0][0]), 0.0)
                    }
                } else {
                    (-half, (-r[0][1]).atan2(r[0][0]), 0.0)
                }
            }
            "ZXY" => {
                let m = r[2][1];
                if m < lock {
                    if m > -lock {
                        (m.asin(), (-r[2][0]).atan2(r[2][2]), (-r[0][1]).atan2(r[1][1]))
                    } else {
                        (-half, 0.0, -r[0][2].atan2(r[0][0]))
                    }
                } else {
                    (half, 0.0, r[0][2].atan2(r[0][0]))
                }
            }
            "XZY" => {
                let m = r[0][1];
                if m < lock {
                    if m > -lock {
                        (r[2][1].atan2(r[1][1]), r[0][2].atan2(r[0][0]), (-m).asin())
                    } else {
                        (r[2][0].atan2(r[2][2]), 0.0, half)
                    }
                } else {
                    ((-r[2][0]).atan2(r[2][2]), 0.0, -half)
                }
            }
            "YZX" => {
                let m = r[1][0];
                if m < lock {
                    if m > -lock {
                        ((-r[1][2]).atan2(r[1][1]), (-r[2][0]).atan2(r[0][0]), m.asin())
                    } else {
                        (0.0, -r[2][1].atan2(r[2][2]), -half)
                    }
                } else {
                    (0.0, r[2][1].atan2(r[2][2]), half)
                }
            }
            _ => {
                let m = r[2][0];
                if m < lock {
                    if m > -lock {
                        (r[2][1].atan2(r[2][2]), (-m).asin(), r[1][0].atan2(r[0][0]))
                    } else {
                        (0.0, half, -r[0][1].atan2(r[0][2]))
                    }
                } else {
                    (0.0, -half, (-r[0][1]).atan2(-r[0][2]))
                }
            }
        }
    }

    pub fn from_axis_angle(axis: V3, angle: f32) -> Rot {
        let [x, y, z] = unit3(axis);
        let (s, c) = (angle.sin(), angle.cos());
        let t = 1.0 - c;
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, xz, yz) = (x * y, x * z, y * z);
        let (xs, ys, zs) = (x * s, y * s, z * s);
        [
            [t * xx + c, t * xy - zs, t * xz + ys],
            [t * xy + zs, t * yy + c, t * yz - xs],
            [t * xz - ys, t * yz + xs, t * zz + c],
        ]
    }

    pub fn to_axis_angle(r: &Rot) -> (V3, f32) {
        let cos = (0.5 * (((r[0][0] + r[1][1]) + r[2][2]) - 1.0)).clamp(-1.0, 1.0);
        let angle = cos.acos();
        if angle == 0.0 {
            return ([1.0, 0.0, 0.0], 0.0);
        }
        if angle < std::f32::consts::PI {
            let skew = [r[2][1] - r[1][2], r[0][2] - r[2][0], r[1][0] - r[0][1]];
            if skew == [0.0, 0.0, 0.0] {
                return (skew, angle);
            }
            return (unit3(skew), angle);
        }
        let (d0, d1, d2) = (r[0][0], r[1][1], r[2][2]);
        let axis = if d0 >= d1 && d0 >= d2 {
            let x = 0.5 * (((d0 - d1) - d2) + 1.0).sqrt();
            let half = 0.5 / x;
            [x, half * r[0][1], half * r[0][2]]
        } else if d1 > d0 && d1 >= d2 {
            let y = 0.5 * (((d1 - d0) - d2) + 1.0).sqrt();
            let half = 0.5 / y;
            [half * r[0][1], y, half * r[1][2]]
        } else {
            let z = 0.5 * (((d2 - d0) - d1) + 1.0).sqrt();
            let half = 0.5 / z;
            [half * r[0][2], half * r[1][2], z]
        };
        (axis, angle)
    }

    pub fn look_along(direction: V3, up: V3) -> Rot {
        const PARALLEL: f32 = 2.5e-13;
        let look = unit3(direction);
        let mut c = cross3(look, unit3(up));
        if dot3(c, c) < PARALLEL {
            c = cross3(look, [1.0, 0.0, 0.0]);
            if dot3(c, c) < PARALLEL {
                c = cross3(look, [0.0, 1.0, 0.0]);
            }
        }
        let right = unit3(c);
        let up = cross3(right, look);
        from_columns(right, up, [-look[0], -look[1], -look[2]])
    }

    pub fn look_g3d(direction: V3) -> Rot {
        let look = unit3(direction);
        let mut up = [0.0, 1.0, 0.0];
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
        from_columns(x, y, z)
    }

    pub fn orthonormalize(r: &Rot) -> Rot {
        let (c0, c1, c2) = (column(r, 0), column(r, 1), column(r, 2));
        let q0 = unit3(c0);
        let d = dot3(q0, c1);
        let q1 = unit3([c1[0] - d * q0[0], c1[1] - d * q0[1], c1[2] - d * q0[2]]);
        let (d0, d1) = (dot3(q0, c2), dot3(q1, c2));
        let q2 = unit3([
            c2[0] - (d0 * q0[0] + d1 * q1[0]),
            c2[1] - (d0 * q0[1] + d1 * q1[1]),
            c2[2] - (d0 * q0[2] + d1 * q1[2]),
        ]);
        from_columns(q0, q1, q2)
    }

    fn quat_from_rot(r: &Rot) -> Quat {
        let trace = (r[0][0] + r[1][1]) + r[2][2];
        if trace > 0.0 {
            let s = (trace + 1.0).sqrt();
            let k = 0.5 / s;
            return [(r[2][1] - r[1][2]) * k, (r[0][2] - r[2][0]) * k, (r[1][0] - r[0][1]) * k, s * 0.5];
        }
        let mut i = if r[1][1] > r[0][0] { 1 } else { 0 };
        if r[2][2] > r[i][i] {
            i = 2;
        }
        let (j, k3) = ((i + 1) % 3, (i + 2) % 3);
        let (first, second) = (j.min(k3), j.max(k3));
        let s = (((1.0 + r[i][i]) - r[first][first]) - r[second][second]).sqrt();
        let mut q = [0.0f32; 4];
        q[i] = s * 0.5;
        let k = 0.5 / s;
        q[3] = (r[k3][j] - r[j][k3]) * k;
        q[j] = (r[j][i] + r[i][j]) * k;
        q[k3] = (r[k3][i] + r[i][k3]) * k;
        q
    }

    #[inline]
    fn quat_dot(a: Quat, b: Quat) -> f32 {
        ftz(ftz(ftz(a[0] * b[0]) + ftz(a[1] * b[1])) + ftz(ftz(a[2] * b[2]) + ftz(a[3] * b[3])))
    }

    pub fn rot_from_quat(q: Quat) -> Rot {
        let d = quat_dot(q, q);
        let k = if d < f32::MIN_POSITIVE { f32::INFINITY } else { 1.0 / d.sqrt() };
        let [x, y, z, w] = q.map(|c| c * k);
        let (x2, y2, z2) = (x + x, y + y, z + z);
        let (xx, xy, xz) = (x * x2, x * y2, x * z2);
        let (yy, yz, zz) = (y * y2, y * z2, z * z2);
        let (wx, wy, wz) = (w * x2, w * y2, w * z2);
        [
            [1.0 - (yy + zz), xy - wz, xz + wy],
            [xy + wz, 1.0 - (xx + zz), yz - wx],
            [xz - wy, yz + wx, 1.0 - (xx + yy)],
        ]
    }

    pub fn rotation_between(a: V3, b: V3) -> Rot {
        let length = ftz(dot3(a, a) * dot3(b, b)).sqrt();
        let w = ftz(length + dot3(a, b));
        let q = if w < 1e-5 * length {
            let axis = if a[0].abs() <= a[1].abs() { [0.0, -a[2], a[1]] } else { [-a[2], 0.0, a[0]] };
            [axis[0], axis[1], axis[2], 0.0]
        } else {
            let c = cross3(a, b);
            [c[0], c[1], c[2], w]
        };
        let qd = quat_dot(q, q);
        let k = if qd < f32::MIN_POSITIVE { f32::INFINITY } else { 1.0 / qd.sqrt() };
        rot_from_quat(q.map(|c| c * k))
    }

    pub fn angle_between(a: &Rot, b: &Rot) -> f64 {
        let prod = |i: usize, j: usize| f64::from(a[i][j]) * f64::from(b[i][j]);
        let col = |c: usize| (prod(0, c) + prod(1, c)) + prod(2, c);
        let x = ((((col(0) + col(1)) + col(2)) - 1.0) / 2.0).clamp(-1.0, 1.0);
        (1.0 - x * x).sqrt().atan2(x)
    }

    pub fn lerp_rotation(a: &Rot, b: &Rot, t: f32) -> Rot {
        const BLEND_ABOVE: f32 = 0.99981;
        if t == 0.0 {
            return *a;
        }
        if t == 1.0 {
            return *b;
        }
        let q0 = quat_from_rot(a);
        let mut q1 = quat_from_rot(b);
        let mut c = quat_dot(q0, q1);
        if c < 0.0 {
            q1 = q1.map(|v| -v);
            c = -c;
        }
        if c > BLEND_ABOVE {
            let s = 1.0 - t;
            let blend = [0, 1, 2, 3].map(|i| q0[i] * s + q1[i] * t);
            let k = 1.0 / quat_dot(blend, blend).sqrt();
            return rot_from_quat(blend.map(|v| v * k));
        }
        let sin_omega = (1.0 - c * c).sqrt();
        let omega = c.acos();
        let k = 1.0 / sin_omega;
        let w0 = ((1.0 - t) * omega).sin() * k;
        let w1 = (t * omega).sin() * k;
        rot_from_quat([0, 1, 2, 3].map(|i| q0[i] * w0 + q1[i] * w1))
    }

    pub fn fuzzy_eq_position(pa: Vec3, pb: Vec3, eps: f32) -> bool {
        let eps = eps.abs();
        for axis in 0..3 {
            let (x, y) = (pa[axis], pb[axis]);
            if x == y {
                continue;
            }
            let scale = x.abs() + 1.0;
            let tol = if scale.is_infinite() { eps } else { eps * scale };
            if !((x - y).abs() <= tol) {
                return false;
            }
        }
        true
    }

    pub fn fuzzy_eq_rotation(ra: &Mat3, rb: &Mat3, eps: f32) -> bool {
        let eps = eps.abs();
        let mut sum = 0.0f32;
        for i in 0..3 {
            let u = ra.col(i);
            for j in 0..3 {
                let v = rb.col(j);
                let dot = u.x * v.x + u.y * v.y + u.z * v.z;
                let res = dot - if i == j { 1.0 } else { 0.0 };
                sum += res * res;
            }
        }
        sum.sqrt() / std::f32::consts::SQRT_2 <= eps
    }

    pub fn orthonormalized_within(rows: Rot, tolerance: f32) -> Rot {
        let (c0, c1, c2) = (column(&rows, 0), column(&rows, 1), column(&rows, 2));
        let off = |a: V3, b: V3, want: f32| (dot3(a, b) - want).abs() > tolerance;
        if !(off(c0, c0, 1.0)
            || off(c1, c1, 1.0)
            || off(c2, c2, 1.0)
            || off(c0, c1, 0.0)
            || off(c0, c2, 0.0)
            || off(c1, c2, 0.0))
        {
            return rows;
        }
        orthonormalize(&rows)
    }

    /// Part CFrame storage: orthonormalized only past 1e-5; non-finite becomes identity.
    pub fn stored_part(xf: Xform) -> Xform {
        let normal = orthonormalized_within(rot_of(&xf.rot), 1e-5);
        let rot = if normal.iter().flatten().all(|v| v.is_finite()) {
            normal
        } else {
            IDENTITY
        };
        Xform { pos: xf.pos, rot: mat3_of(rot) }
    }

    /// Joint C0/C1 storage: orthonormalized past 5e-7; keeps NaN on degenerate input.
    pub fn stored_joint(xf: Xform) -> Xform {
        let normal = orthonormalized_within(rot_of(&xf.rot), 5e-7);
        Xform { pos: xf.pos, rot: mat3_of(normal) }
    }

    fn unit_f32(v: Vec3) -> Vec3 {
        let len = v.dot(v);
        if len > 0.0 { v * (1.0 / len.sqrt()) } else { v }
    }

    fn unit_twice(v: Vec3) -> Vec3 {
        unit_f32(unit_f32(v))
    }

    fn axes_frame(x: Vec3, y: Vec3, pos: Vec3) -> Xform {
        let along = x.dot(y);
        let y = unit_twice(y - along * x);
        Xform { pos, rot: Mat3::from_cols(x, y, x.cross(y)) }
    }

    /// Attachment / Bone CFrame storage (adapted from roblox-engine-emulator).
    /// Attachment / Bone CFrame storage returning `(result, axis_accepted, secondary_accepted)`
    /// (adapted from roblox-engine-emulator).
    pub fn stored_attachment_flags(held: Xform, written: Xform) -> (Xform, bool, bool) {
        const AXIS_MIN: f32 = 1e-4;
        let moved = Xform { pos: written.pos, rot: held.rot };
        let axis = written.rot.x_axis;
        let (turned, against, axis_taken) = if axis.length() < AXIS_MIN || axis == moved.rot.x_axis {
            (moved, moved.rot.x_axis, false)
        } else {
            let x = unit_twice(axis);
            let old_y = moved.rot.y_axis;
            let t = if x.cross(old_y).length() < AXIS_MIN {
                let y = unit_twice(moved.rot.z_axis.cross(x) + Vec3::ZERO);
                Xform { pos: moved.pos, rot: Mat3::from_cols(x, y, x.cross(y)) }
            } else {
                axes_frame(x, old_y, moved.pos)
            };
            let against = (axis.as_dvec3() / axis.as_dvec3().length()).as_vec3();
            (t, against, true)
        };
        let secondary = written.rot.y_axis;
        if against.cross(secondary).length() < AXIS_MIN || secondary == turned.rot.y_axis {
            return (turned, axis_taken, false);
        }
        (axes_frame(turned.rot.x_axis, secondary, turned.pos), axis_taken, true)
    }

    /// Attachment / Bone CFrame storage (adapted from roblox-engine-emulator).
    pub fn stored_attachment(held: Xform, written: Xform) -> Xform {
        stored_attachment_flags(held, written).0
    }

    /// BasePart Orientation/Rotation read rounding: nearest 1/1000th of a degree,
    /// half up (adapted from roblox-engine-emulator).
    #[inline]
    pub fn part_degrees(deg: Vec3) -> Vec3 {
        let round = |angle: f32| (((angle as f64) * 1000.0 + 0.5).floor() / 1000.0) as f32;
        Vec3::new(round(deg.x), round(deg.y), round(deg.z))
    }

    #[inline]
    pub(crate) fn sines_deg(deg: Vec3) -> (f32, f32, f32, f32, f32, f32) {
        let rad = |a: f32| a * std::f32::consts::PI / 180.0;
        let (x, y, z) = (rad(deg.x), rad(deg.y), rad(deg.z));
        (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos())
    }

    /// `parent:Inverse() * world` in Roblox f32 evaluation order (adapted from
    /// roblox-engine-emulator).
    pub fn object_space(parent: &Xform, world: &Xform) -> Xform {
        let p = parent.pos;
        let t = transpose(&rot_of(&parent.rot));
        let inv_p = [0, 1, 2].map(|i| 0.0 - ((t[i][0] * p.x + t[i][1] * p.y) + t[i][2] * p.z));
        let wp = world.pos;
        let wr = rot_of(&world.rot);
        let local_p = mat_vec(&t, [wp.x, wp.y, wp.z]);
        let rot = mat_mul(&t, &wr);
        Xform {
            pos: Vec3::new(local_p[0] + inv_p[0], local_p[1] + inv_p[1], local_p[2] + inv_p[2]),
            rot: mat3_of(rot),
        }
    }

    /// `parent:VectorToObjectSpace(v)` in Roblox f32 evaluation order.
    pub fn vector_to_object(parent: &Xform, v: Vec3) -> Vec3 {
        let t = transpose(&rot_of(&parent.rot));
        let r = mat_vec(&t, [v.x, v.y, v.z]);
        Vec3::new(r[0], r[1], r[2])
    }

    /// Attachment `Axis` write (adapted from roblox-engine-emulator).
    pub fn with_axis(held: Xform, axis: Vec3) -> Xform {
        const AXIS_MIN: f32 = 1e-4;
        if axis.length() < AXIS_MIN || axis == held.rot.x_axis {
            return held;
        }
        let x = unit_twice(axis);
        let old_y = held.rot.y_axis;
        if x.cross(old_y).length() < AXIS_MIN {
            let y = unit_twice(held.rot.z_axis.cross(x) + Vec3::ZERO);
            Xform { pos: held.pos, rot: Mat3::from_cols(x, y, x.cross(y)) }
        } else {
            axes_frame(x, old_y, held.pos)
        }
    }

    /// Attachment `SecondaryAxis` write (adapted from roblox-engine-emulator).
    pub fn with_secondary_axis(held: Xform, secondary: Vec3) -> Xform {
        const AXIS_MIN: f32 = 1e-4;
        if held.rot.x_axis.cross(secondary).length() < AXIS_MIN || secondary == held.rot.y_axis {
            return held;
        }
        axes_frame(held.rot.x_axis, secondary, held.pos)
    }

    pub fn to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
        let v = r.max(g).max(b);
        if v == 0.0 {
            return (0.0, 0.0, v);
        }
        let x = r.min(g).min(b);
        let s = (v - x) / v;
        if s == 0.0 {
            return (0.0, s, v);
        }
        let d = v - x;
        let (rn, gn, bn) = ((v - r) / d, (v - g) / d, (v - b) / d);
        let h = if r == v {
            if g == x { 5.0 + bn } else { 1.0 - gn }
        } else if g == v {
            if b == x { 1.0 + rn } else { 3.0 - bn }
        } else if r == x {
            3.0 + gn
        } else {
            5.0 - rn
        };
        (h / 6.0, s, v)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Ray {
    pub origin: Vec3,
    pub dir: Vec3,
}

impl Ray {
    pub fn at(&self, t: f32) -> Vec3 {
        self.origin + self.dir * t
    }

    /// Distance along the ray to an oriented box, if it is hit.
    /// Like hit_obb, but a ray that starts inside the box doesn't hit it
    /// (Roblox's WorldRoot:Raycast rule).
    pub fn enter_obb(&self, xf: &Xform, size: Vec3) -> Option<f32> {
        let local = xf.rot.transpose() * (self.origin - xf.pos);
        if local.abs().cmple(size * 0.5).all() {
            return None;
        }
        self.hit_obb(xf, size)
    }

    pub fn hit_obb(&self, xf: &Xform, size: Vec3) -> Option<f32> {
        let inv = xf.rot.transpose();
        let o = inv * (self.origin - xf.pos);
        let d = inv * self.dir;
        let half = size * 0.5;
        let mut tmin = f32::NEG_INFINITY;
        let mut tmax = f32::INFINITY;
        for i in 0..3 {
            if d[i].abs() < 1e-8 {
                if o[i] < -half[i] || o[i] > half[i] {
                    return None;
                }
            } else {
                let t1 = (-half[i] - o[i]) / d[i];
                let t2 = (half[i] - o[i]) / d[i];
                tmin = tmin.max(t1.min(t2));
                tmax = tmax.min(t1.max(t2));
            }
        }
        if tmax >= tmin.max(0.0) {
            Some(tmin.max(0.0))
        } else {
            None
        }
    }

    pub fn hit_plane(&self, point: Vec3, normal: Vec3) -> Option<f32> {
        let denom = normal.dot(self.dir);
        if denom.abs() < 1e-6 {
            return None;
        }
        let t = (point - self.origin).dot(normal) / denom;
        (t >= 0.0).then_some(t)
    }

    /// Parameter `s` of the point on the line `p + s*axis` closest to this ray.
    /// Computed in `f64` to prevent cancellation for nearly-parallel rays or
    /// long camera-to-gizmo distances.
    pub fn closest_on_line(&self, p: Vec3, axis: Vec3) -> Option<f32> {
        let w0 = p.as_dvec3() - self.origin.as_dvec3();
        let ax = axis.as_dvec3();
        let rd = self.dir.as_dvec3();
        let a = ax.dot(ax);
        let b = ax.dot(rd);
        let c = rd.dot(rd);
        let d = ax.dot(w0);
        let e = rd.dot(w0);
        let denom = a * c - b * b;
        if denom.abs() < 1e-10 {
            return None;
        }
        let s = (b * e - c * d) / denom;
        s.is_finite().then_some(s as f32)
    }
}

pub fn snap(v: f32, inc: f32) -> f32 {
    if inc > 0.0 {
        let inc = inc as f64;
        (((v as f64) / inc).round() * inc) as f32
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cframe_roundtrip() {
        let xf = Xform::from_orientation_deg(Vec3::new(1.0, 2.0, 3.0), Vec3::new(10.0, 20.0, 30.0));
        let back = Xform::from_cframe(&xf.to_cframe());
        assert!((back.pos - xf.pos).length() < 1e-5);
        let o = back.orientation_deg();
        assert!((o - Vec3::new(10.0, 20.0, 30.0)).length() < 1e-3, "{o:?}");
    }

    #[test]
    fn ray_hits_box() {
        let r = Ray {
            origin: Vec3::new(0.0, 0.0, 10.0),
            dir: Vec3::NEG_Z,
        };
        let t = r
            .hit_obb(
                &Xform {
                    pos: Vec3::ZERO,
                    rot: Mat3::IDENTITY,
                },
                Vec3::splat(2.0),
            )
            .unwrap();
        assert!((t - 9.0).abs() < 1e-5);
    }

    #[test]
    fn enter_obb_ignores_box_containing_origin() {
        let xf = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        };
        let inside = Ray {
            origin: Vec3::new(0.2, -0.3, 0.4),
            dir: Vec3::NEG_Z,
        };
        assert_eq!(inside.enter_obb(&xf, Vec3::splat(4.0)), None);

        let outside = Ray {
            origin: Vec3::new(0.0, 0.0, 10.0),
            dir: Vec3::NEG_Z,
        };
        let t = outside.enter_obb(&xf, Vec3::splat(4.0)).unwrap();
        assert!((t - 8.0).abs() < 1e-5);
    }

    #[test]
    fn relative_xform_and_ray_math_stay_exact_far_from_origin() {
        let base = Vec3::new(100_000.0, 50_000.0, -100_000.0);
        let parent = Xform { pos: base, rot: Mat3::from_rotation_y(0.7) };
        let child_local = Xform {
            pos: Vec3::new(1.25, -0.5, 2.75),
            rot: Mat3::from_rotation_x(0.4),
        };
        let child_world = cf_mul(&parent, &child_local);
        let recovered = parent.to_local(&child_world);
        assert!(
            (recovered.pos - child_local.pos).length() < 1e-2,
            "to_local pos drift at 100k studs: got {:?}, want {:?}",
            recovered.pos,
            child_local.pos
        );
        // Apply 90° rotation about `base` to a part 2 studs away: no world-origin cancellation.
        let part = Xform { pos: base + Vec3::new(2.0, 0.0, 0.0), rot: Mat3::IDENTITY };
        let rot90 = Xform::round_rotation_if_exact(Mat3::from_rotation_y(std::f32::consts::FRAC_PI_2));
        assert_eq!(rot90.x_axis, Vec3::new(0.0, 0.0, -1.0));
        assert_eq!(rot90.y_axis, Vec3::Y);
        assert_eq!(rot90.z_axis, Vec3::new(1.0, 0.0, 0.0));
        let turned = part.apply_about(base, base, rot90);
        let want = base + Vec3::new(0.0, 0.0, -2.0);
        assert!((turned.pos - want).length() < 1e-4, "apply_about drift: {:?} vs {:?}", turned.pos, want);

        // Closest point on axis at 100k studs stays exact in f64.
        let ray = Ray {
            origin: base + Vec3::new(0.0, 5.0, 20.0),
            dir: Vec3::new(0.125, -0.25, -1.0).normalize(),
        };
        let s = ray.closest_on_line(base, Vec3::X).expect("closest_on_line");
        assert!((s - 2.5).abs() < 1e-3, "expected s≈2.5, got {s}");
    }
}
