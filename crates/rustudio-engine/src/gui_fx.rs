//! ParticleEmitter2D and UIBlur in the GUI walk.
//!
//! Studio 0.744 has both classes but draws neither (its UIParticles /
//! UIBlur flags are off; forced on in a offline Studio they still drew
//! nothing), so these follow the properties' meaning, ParticleEmitter's
//! rules carried to the plane (checks/parity/gui_input.md):
//!
//! - ParticleEmitter2D, a child of a GuiObject: Rate per second while
//!   Enabled, plus Emit(n); born at the parent's centre (EmissionMode Point)
//!   or anywhere in its box (BoundingBox), moved by EmissionOffset and a
//!   random share of EmissionSpread; heading EmissionAngle (degrees
//!   clockwise from up) ± SpreadAngle / 2 at Speed px/s; Acceleration px/s²,
//!   Drag halving speed every 1 / Drag s; Lifetime, Rotation, RotSpeed;
//!   Size / Squash / Transparency / Color over the particle's life (each
//!   particle keeps its own envelope draw); Brightness and LightEmission
//!   lighten; TimeScale; LockedToParent keeps them in the parent's frame;
//!   flipbooks (Grid2x2 / 4x4 / 8x8 / Custom, Loop / OneShot / PingPong /
//!   Random at FlipbookFramerate).
//! - UIBlur, a child of a GuiObject on a ScreenGui: what lies behind the
//!   object (the 3D view and the GUI drawn before it) averaged over a disc
//!   of taps (Light 4, Medium 8, Heavy 16 px), tinted by Color, faded out by
//!   Transparency.

use egui::epaint::Vertex;
use egui::Shape;
use glam::Vec2;

use super::walk::{Down, Item, Walk};
use super::*;

#[derive(Default)]
pub(crate) struct Emitter {
    parts: Vec<Particle>,
    accum: f32,
    pending: u32,
    rng: u64,
}

struct Particle {
    pos: Vec2,
    vel: Vec2,
    age: f32,
    life: f32,
    rot: f32,
    spin: f32,
    /// −1..1, this particle's draw within the sequences' envelopes.
    env: f32,
    frame0: f32,
    fps: f32,
}

impl Emitter {
    fn rand(&mut self) -> f32 {
        // xorshift64*
        if self.rng == 0 {
            self.rng = 0x9E37_79B9_7F4A_7C15;
        }
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }
}

fn nseq(d: &Document, r: Ref, k: &str, dflt: f32) -> Vec<(f32, f32, f32)> {
    match d.prop(r, k) {
        Some(Variant::NumberSequence(s)) if !s.keypoints.is_empty() => {
            s.keypoints.iter().map(|k| (k.time, k.value, k.envelope)).collect()
        }
        Some(v) => vec![(0.0, f32_of(Some(v)).unwrap_or(dflt), 0.0)],
        None => vec![(0.0, dflt, 0.0)],
    }
}

fn nseq_at(k: &[(f32, f32, f32)], t: f32, e: f32) -> f32 {
    let v = |i: usize| k[i].1 + k[i].2 * e;
    if k.len() == 1 || t <= k[0].0 {
        return v(0);
    }
    for i in 1..k.len() {
        if t <= k[i].0 {
            let span = (k[i].0 - k[i - 1].0).max(1e-6);
            return v(i - 1) + (v(i) - v(i - 1)) * ((t - k[i - 1].0) / span);
        }
    }
    v(k.len() - 1)
}

fn cseq(d: &Document, r: Ref) -> Vec<(f32, [f32; 3])> {
    match d.prop(r, "Color") {
        Some(Variant::ColorSequence(s)) if !s.keypoints.is_empty() => {
            s.keypoints.iter().map(|k| (k.time, [k.color.r, k.color.g, k.color.b])).collect()
        }
        Some(Variant::Color3(c)) => vec![(0.0, [c.r, c.g, c.b])],
        _ => vec![(0.0, [1.0; 3])],
    }
}

fn cseq_at(k: &[(f32, [f32; 3])], t: f32) -> [f32; 3] {
    if k.len() == 1 || t <= k[0].0 {
        return k[0].1;
    }
    for i in 1..k.len() {
        if t <= k[i].0 {
            let f = (t - k[i - 1].0) / (k[i].0 - k[i - 1].0).max(1e-6);
            let (a, b) = (k[i - 1].1, k[i].1);
            return [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f];
        }
    }
    k[k.len() - 1].1
}

fn range(d: &Document, r: Ref, k: &str, dflt: (f32, f32)) -> (f32, f32) {
    match d.prop(r, k) {
        Some(Variant::NumberRange(n)) => (n.min, n.max),
        Some(v) => {
            let x = f32_of(Some(v)).unwrap_or(dflt.0);
            (x, x)
        }
        None => dflt,
    }
}

fn v2(d: &Document, r: Ref, k: &str) -> Vec2 {
    match d.prop(r, k) {
        Some(Variant::Vector2(v)) => Vec2::new(v.x, v.y),
        _ => Vec2::ZERO,
    }
}

fn texture_of(d: &Document, r: Ref) -> String {
    match d.prop(r, "TextureContent") {
        Some(Variant::Content(c)) => c.as_uri().map(|s| s.to_string()).unwrap_or_default(),
        Some(Variant::ContentId(c)) => c.as_str().to_string(),
        Some(Variant::String(s)) => s,
        _ => "rbxasset://textures/particles/sparkles_main.dds".to_string(),
    }
}

impl Gui {
    /// Once a frame, before walking: the frame time and the scripts'
    /// Emit / Clear calls.
    pub(super) fn fx_frame(&mut self, doc: &Document) {
        let now = rustudio_core::time::Instant::now();
        let dt = self
            .p2d_clock
            .map(|t| now.duration_since(t).as_secs_f32().min(0.1))
            .unwrap_or(0.0);
        self.p2d_clock = Some(now);
        self.p2d_dt = dt;
        for (r, n) in std::mem::take(&mut super::share().p2d) {
            let e = self.p2d.entry(r).or_default();
            if n == 0 {
                e.parts.clear();
                e.pending = 0;
            } else {
                e.pending += n;
            }
        }
        self.p2d.retain(|r, _| doc.exists(*r));
    }
}

/// A rounded rectangle's outline with `n` segments per corner and individual
/// per-corner radii `[TL, TR, BR, BL]` (so two outlines of different radii pair
/// up point by point).
fn rounded_n_radii(rect: Rect, radii: [f32; 4], n: usize) -> Vec<Pos2> {
    let r = clamp_corner_radii(rect, radii);
    let mut pts = Vec::with_capacity(4 * (n + 1));
    for (c, rad, start) in [
        (Pos2::new(rect.left() + r[0], rect.top() + r[0]), r[0], 180.0f32),
        (Pos2::new(rect.right() - r[1], rect.top() + r[1]), r[1], 270.0),
        (Pos2::new(rect.right() - r[2], rect.bottom() - r[2]), r[2], 0.0),
        (Pos2::new(rect.left() + r[3], rect.bottom() - r[3]), r[3], 90.0),
    ] {
        for k in 0..=n {
            let a = (start + 90.0 * k as f32 / n as f32).to_radians();
            pts.push(Pos2::new(c.x + rad * a.cos(), c.y + rad * a.sin()));
        }
    }
    pts
}

/// CSS/Roblox cubic corner smoothing when growing/shrinking a shadow corner by `spread`.
fn shadow_corner_radius(r: f32, spread: f32) -> f32 {
    if spread >= 0.0 {
        if r <= 0.0 {
            0.0
        } else if r < spread {
            let t = 1.0 - r / spread.max(1e-6);
            r + spread * (1.0 - t * t * t)
        } else {
            r + spread
        }
    } else {
        let s = -spread;
        if r <= 0.0 {
            0.0
        } else if r < s {
            let t = 1.0 - r / s.max(1e-6);
            (r - s * (1.0 - t * t * t)).max(0.0)
        } else {
            (r - s).max(0.0)
        }
    }
}

/// Subtracts a clockwise convex polygon `hole` from `m`, returning the exact
/// portion of `m` lying outside `hole` (used for `ShowBehindParent = false`
/// shadow knockout with Offset and `Inset = true` shadow bands).
fn subtract_convex_from_mesh(m: Mesh, hole: &[Pos2]) -> Mesh {
    if hole.len() < 3 || m.indices.is_empty() {
        return m;
    }
    let mut hole_bounds = Rect::NOTHING;
    for &p in hole {
        hole_bounds.extend_with(p);
    }
    // Deduplicate consecutive identical vertices so every edge has non-zero length.
    let mut edges: Vec<(Pos2, Pos2)> = Vec::with_capacity(hole.len());
    for i in 0..hole.len() {
        let a = hole[i];
        let b = hole[(i + 1) % hole.len()];
        if (b - a).length_sq() > 1e-8 {
            edges.push((a, b));
        }
    }
    if edges.len() < 3 {
        return m;
    }
    let mut out = Mesh::with_texture(m.texture_id);
    let mut rem: Vec<Vec<Vertex>> = Vec::new();
    let mut next_rem: Vec<Vec<Vertex>> = Vec::new();
    let mut outside: Vec<Vec<Vertex>> = Vec::new();
    for tri in m.indices.chunks_exact(3) {
        let (Some(va), Some(vb), Some(vc)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else { continue };
        let mut tb = Rect::from_two_pos(va.pos, vb.pos);
        tb.extend_with(vc.pos);
        if !tb.intersects(hole_bounds) {
            let base = out.vertices.len() as u32;
            out.vertices.extend_from_slice(&[*va, *vb, *vc]);
            out.indices.extend_from_slice(&[base, base + 1, base + 2]);
            continue;
        }
        rem.clear();
        rem.push(vec![*va, *vb, *vc]);
        outside.clear();
        for &(pa, pb) in &edges {
            if rem.is_empty() {
                break;
            }
            let e = pb - pa;
            // Clockwise hole: cross(e, p - pa) >= 0 is INSIDE hole, < 0 is OUTSIDE.
            let signed = |p: Pos2| e.x * (p.y - pa.y) - e.y * (p.x - pa.x);
            next_rem.clear();
            for poly in &rem {
                let len = poly.len();
                let mut inside_p = Vec::with_capacity(len + 1);
                let mut outside_p = Vec::with_capacity(len + 1);
                for k in 0..len {
                    let a = &poly[k];
                    let b = &poly[(k + 1) % len];
                    let da = signed(a.pos);
                    let db = signed(b.pos);
                    if da >= -1e-5 {
                        inside_p.push(*a);
                    }
                    if da <= 1e-5 {
                        outside_p.push(*a);
                    }
                    if (da > 1e-5 && db < -1e-5) || (da < -1e-5 && db > 1e-5) {
                        let t = (da / (da - db)).clamp(0.0, 1.0);
                        let mid = lerp_vertex(a, b, t);
                        inside_p.push(mid);
                        outside_p.push(mid);
                    }
                }
                if inside_p.len() >= 3 {
                    next_rem.push(inside_p);
                }
                if outside_p.len() >= 3 {
                    outside.push(outside_p);
                }
            }
            std::mem::swap(&mut rem, &mut next_rem);
        }
        for poly in &outside {
            let base = out.vertices.len() as u32;
            let n = poly.len() as u32;
            out.vertices.extend_from_slice(poly);
            for k in 1..n - 1 {
                out.indices.extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    out
}

impl Walk<'_, '_> {
    /// The ParticleEmitter2D children of `host` (drawn over it, under its
    /// children).
    pub(super) fn particles(&mut self, host: Ref, rect: Rect, me: &Down) {
        let d = self.input.doc;
        let emitters: Vec<Ref> = children(d, host)
            .into_iter()
            .filter(|c| d.class_of(*c).is_some_and(|k| k == "ParticleEmitter2D"))
            .collect();
        // (particles move every frame)
        if !emitters.is_empty() { self.gui.no_cache = Some("particles2d"); }
        for em in emitters {
            self.emitter(em, rect, me);
        }
    }

    fn emitter(&mut self, em: Ref, rect: Rect, me: &Down) {
        let d = self.input.doc;
        let ts = num(d, em, "TimeScale", 1.0).max(0.0);
        let dt = self.gui.p2d_dt * ts;
        let locked = boolp(d, em, "LockedToParent", false);
        let origin = Vec2::new(rect.min.x, rect.min.y);
        let rate = num(d, em, "Rate", 20.0).max(0.0);
        let enabled = boolp(d, em, "Enabled", true);
        let life = range(d, em, "Lifetime", (5.0, 10.0));
        let speed = range(d, em, "Speed", (64.0, 64.0));
        let rotation = range(d, em, "Rotation", (0.0, 0.0));
        let rotspeed = range(d, em, "RotSpeed", (0.0, 0.0));
        let angle = num(d, em, "EmissionAngle", 0.0);
        let spread = num(d, em, "SpreadAngle", 0.0);
        let point = enum_u32(d.prop(em, "EmissionMode")).unwrap_or(1) == 0;
        let offset = v2(d, em, "EmissionOffset") * me.scale;
        let espread = v2(d, em, "EmissionSpread") * me.scale;
        let accel = v2(d, em, "Acceleration") * me.scale;
        let drag = num(d, em, "Drag", 0.0);
        let fps_r = range(d, em, "FlipbookFramerate", (1.0, 1.0));
        let flip_mode = enum_u32(d.prop(em, "FlipbookMode")).unwrap_or(0);
        let layout = enum_u32(d.prop(em, "FlipbookLayout")).unwrap_or(0);
        let (fx, fy) = match layout {
            1 => (2, 2),
            2 => (4, 4),
            3 => (8, 8),
            4 => (
                (num(d, em, "FlipbookSizeX", 1.0) as u32).max(1),
                (num(d, em, "FlipbookSizeY", 1.0) as u32).max(1),
            ),
            _ => (1, 1),
        };
        let frames = (fx * fy) as f32;
        let start_random = boolp(d, em, "FlipbookStartRandom", false);
        let e = self.gui.p2d.entry(em).or_default();
        // Births.
        let mut births = std::mem::take(&mut e.pending);
        if enabled && dt > 0.0 {
            e.accum += rate * dt;
            let n = e.accum.floor();
            e.accum -= n;
            births += n as u32;
        }
        for _ in 0..births.min(10_000) {
            let mut p = if point {
                Vec2::new(rect.center().x, rect.center().y)
            } else {
                Vec2::new(rect.min.x + e.rand() * rect.width(), rect.min.y + e.rand() * rect.height())
            };
            p += offset + Vec2::new((e.rand() - 0.5) * espread.x, (e.rand() - 0.5) * espread.y);
            if locked {
                p -= origin;
            }
            let a = (angle + (e.rand() - 0.5) * spread).to_radians();
            let s = (speed.0 + e.rand() * (speed.1 - speed.0)) * me.scale;
            let lf = life.0 + e.rand() * (life.1 - life.0);
            let part = Particle {
                pos: p,
                vel: Vec2::new(a.sin(), -a.cos()) * s,
                age: 0.0,
                life: lf.max(1e-3),
                rot: rotation.0 + e.rand() * (rotation.1 - rotation.0),
                spin: rotspeed.0 + e.rand() * (rotspeed.1 - rotspeed.0),
                env: e.rand() * 2.0 - 1.0,
                frame0: if start_random { (e.rand() * frames).floor() } else { 0.0 },
                fps: fps_r.0 + e.rand() * (fps_r.1 - fps_r.0),
            };
            e.parts.push(part);
        }
        // Motion.
        let keep = 0.5f32.powf(drag * dt);
        for p in &mut e.parts {
            p.vel += accel * dt;
            p.vel *= keep;
            p.pos += p.vel * dt;
            p.rot += p.spin * dt;
            p.age += dt;
        }
        e.parts.retain(|p| p.age < p.life);
        if e.parts.is_empty() {
            return;
        }
        // Drawing.
        let size = nseq(d, em, "Size", 32.0);
        let squash = nseq(d, em, "Squash", 0.0);
        let transp = nseq(d, em, "Transparency", 0.0);
        let color = cseq(d, em);
        let bright = num(d, em, "Brightness", 1.0).max(0.0);
        let light = num(d, em, "LightEmission", 0.0).clamp(0.0, 1.0);
        let tex_id = texture_of(d, em);
        let tex = self
            .gui
            .texture(self.ctx, self.input.store, self.input.doc_dir, &tex_id)
            .map(|t| t.0);
        let e = self.gui.p2d.get(&em).expect("emitter");
        let mut mesh = egui::epaint::Mesh::with_texture(tex.unwrap_or_default());
        for p in &e.parts {
            let t = (p.age / p.life).clamp(0.0, 1.0);
            let s = nseq_at(&size, t, p.env).max(0.0) * me.scale;
            let q = nseq_at(&squash, t, p.env);
            let (w, h) = (s * 2f32.powf(-q) * 0.5, s * 2f32.powf(q) * 0.5);
            let a = (1.0 - nseq_at(&transp, t, p.env)).clamp(0.0, 1.0) * me.alpha;
            if a <= 0.0 || s <= 0.0 {
                continue;
            }
            let c = cseq_at(&color, t);
            let k = bright * (1.0 + light);
            let col = Color32::from_rgba_unmultiplied(
                ((c[0] * k * me.tint[0]).min(1.0) * 255.0) as u8,
                ((c[1] * k * me.tint[1]).min(1.0) * 255.0) as u8,
                ((c[2] * k * me.tint[2]).min(1.0) * 255.0) as u8,
                (a * 255.0) as u8,
            );
            // Flipbook frame.
            let frame = if frames > 1.0 {
                let n = p.frame0 + p.age * p.fps;
                (match flip_mode {
                    1 => n.min(frames - 1.0),
                    2 => {
                        let period = (2.0 * frames - 2.0).max(1.0);
                        let m = n % period;
                        if m < frames { m } else { period - m }
                    }
                    3 => p.frame0,
                    _ => n % frames,
                })
                .floor()
            } else {
                0.0
            };
            let (col_i, row_i) = (frame as u32 % fx, frame as u32 / fx);
            let uv0 = egui::pos2(col_i as f32 / fx as f32, row_i as f32 / fy as f32);
            let uv1 = egui::pos2((col_i + 1) as f32 / fx as f32, (row_i + 1) as f32 / fy as f32);
            let centre = if locked { p.pos + origin } else { p.pos };
            let (sn, cs) = p.rot.to_radians().sin_cos();
            let corner = |x: f32, y: f32| egui::pos2(centre.x + x * cs - y * sn, centre.y + x * sn + y * cs);
            let base = mesh.vertices.len() as u32;
            for (pos, uv) in [
                (corner(-w, -h), uv0),
                (corner(w, -h), egui::pos2(uv1.x, uv0.y)),
                (corner(w, h), uv1),
                (corner(-w, h), egui::pos2(uv0.x, uv1.y)),
            ] {
                mesh.vertices.push(Vertex { pos, uv: if tex.is_some() { uv } else { egui::epaint::WHITE_UV }, color: col });
            }
            mesh.indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        if !mesh.indices.is_empty() {
            let mut at = *me;
            if self.global_z {
                at.z = num(d, em, "ZIndex", 1.0) as i32;
            }
            self.push_item(Shape::Mesh(mesh.into()), &at);
        }
    }

    /// Outer drop shadows (`UIShadow`, Enabled, Mode Shape, Inset false), drawn
    /// behind the host's background in ZIndex order. Supports per-corner radii,
    /// `Offset`, `Spread`, `BlurRadius` (clamped 0..=1000), `ShowBehindParent`
    /// knockout (with Offset), and child `UIGradient`.
    pub(super) fn shadow(&mut self, host: Ref, rect: Rect, corner: [f32; 4], me: &Down) {
        let d = self.input.doc;
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let mut shadows: Vec<Ref> = children(d, host)
            .into_iter()
            .filter(|c| d.class_of(*c).is_some_and(|k| k == "UIShadow"))
            .filter(|c| boolp(d, *c, "Enabled", true) && !boolp(d, *c, "Inset", false))
            .filter(|c| enum_u32(d.prop(*c, "Mode")).unwrap_or(0) == 0)
            .collect();
        if shadows.is_empty() {
            return;
        }
        shadows.sort_by_key(|c| num(d, *c, "ZIndex", 0.0) as i32);
        let short = rect.width().min(rect.height());
        let parent_hole = rounded_n_radii(rect, corner, 6);
        for sh in shadows {
            let a = (1.0 - num(d, sh, "Transparency", 0.0)).clamp(0.0, 1.0) * me.alpha;
            if a <= 0.0 {
                continue;
            }
            let c = color(d, sh, "Color", [0.0, 0.0, 0.0]);
            let ct = [c[0] * me.tint[0], c[1] * me.tint[1], c[2] * me.tint[2]];
            let br = udim(d, sh, "BlurRadius");
            let blur = (br[0] * short + br[1] * me.scale).clamp(0.0, 1000.0);
            let o = udim2(d, sh, "Offset");
            let offset = egui::vec2(o[0] * rect.width() + o[1] * me.scale, o[2] * rect.height() + o[3] * me.scale);
            let sp = udim2(d, sh, "Spread");
            let spread = egui::vec2(sp[0] * rect.width() + sp[1] * me.scale, sp[2] * rect.height() + sp[3] * me.scale);
            let base = rect.translate(offset).expand2(spread);
            if base.width() <= 0.0 || base.height() <= 0.0 {
                continue;
            }
            let show_behind = boolp(d, sh, "ShowBehindParent", true);
            let grad = child_of_class(d, sh, "UIGradient").map(|g| Grad::new(d, g, base));
            let spread_min = spread.x.min(spread.y);
            let base_radii = corner.map(|r| shadow_corner_radius(r, spread_min));
            let half = blur * 0.5;
            let fade = |e: f32| -> f32 {
                if half <= 0.0 {
                    return if e <= 0.0 { 1.0 } else { 0.0 };
                }
                let t = ((e + half) / (2.0 * half)).clamp(0.0, 1.0);
                1.0 - t * t * (3.0 - 2.0 * t)
            };
            let start = -half;
            let end = half;
            let ring = |e: f32| {
                let r = base.expand(e);
                let rr = base_radii.map(|rad| (rad + e).max(0.0));
                rounded_n_radii(r, rr, 6)
            };
            let paint_ring = |_p: Pos2, e: f32| -> Color32 {
                let fa = fade(e);
                if grad.is_some() {
                    let av = (fa * 255.0).round().clamp(0.0, 255.0) as u8;
                    Color32::from_rgba_premultiplied(av, av, av, av)
                } else {
                    rgba(ct, a * fa)
                }
            };
            let mut mesh = Mesh::default();
            let inner_rect = base.expand(start);
            if inner_rect.width() > 0.0 && inner_rect.height() > 0.0 {
                mesh.append(fill_mesh(&ring(start), &|p| paint_ring(p, start)));
            }
            if end > start {
                let steps = 8;
                let polys: Vec<(Vec<Pos2>, f32)> = (0..=steps)
                    .map(|k| {
                        let e = start + (end - start) * k as f32 / steps as f32;
                        (ring(e), e)
                    })
                    .collect();
                let n = polys[0].0.len() as u32;
                let v0 = mesh.vertices.len() as u32;
                for (pts, e) in &polys {
                    for p in pts {
                        mesh.vertices.push(Vertex { pos: *p, uv: egui::epaint::WHITE_UV, color: paint_ring(*p, *e) });
                    }
                }
                for k in 0..steps as u32 {
                    let (ia, ib) = (v0 + k * n, v0 + (k + 1) * n);
                    for i in 0..n {
                        let j = (i + 1) % n;
                        mesh.indices.extend_from_slice(&[ia + i, ib + i, ib + j, ia + i, ib + j, ia + j]);
                    }
                }
            }
            if !show_behind {
                mesh = subtract_convex_from_mesh(mesh, &parent_hole);
            }
            if let Some(gr) = &grad {
                let col_fn = |p: Pos2| {
                    let (gc, gt) = gr.at(p);
                    rgba([ct[0] * gc[0], ct[1] * gc[1], ct[2] * gc[2]], a * (1.0 - gt))
                };
                mesh = gr.mesh(mesh, &col_fn);
            }
            if !mesh.vertices.is_empty() {
                self.push_item(Shape::Mesh(mesh.into()), me);
            }
        }
    }

    /// Inner shadows (`UIShadow`, Enabled, Mode Shape, Inset true), drawn inside
    /// the host's rounded rectangle over its background/content.
    pub(super) fn shadow_inset(&mut self, host: Ref, rect: Rect, corner: [f32; 4], me: &Down) {
        let d = self.input.doc;
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let mut shadows: Vec<Ref> = children(d, host)
            .into_iter()
            .filter(|c| d.class_of(*c).is_some_and(|k| k == "UIShadow"))
            .filter(|c| boolp(d, *c, "Enabled", true) && boolp(d, *c, "Inset", false))
            .filter(|c| enum_u32(d.prop(*c, "Mode")).unwrap_or(0) == 0)
            .collect();
        if shadows.is_empty() {
            return;
        }
        shadows.sort_by_key(|c| num(d, *c, "ZIndex", 0.0) as i32);
        let short = rect.width().min(rect.height());
        for sh in shadows {
            let a = (1.0 - num(d, sh, "Transparency", 0.0)).clamp(0.0, 1.0) * me.alpha;
            if a <= 0.0 {
                continue;
            }
            let c = color(d, sh, "Color", [0.0, 0.0, 0.0]);
            let ct = [c[0] * me.tint[0], c[1] * me.tint[1], c[2] * me.tint[2]];
            let br = udim(d, sh, "BlurRadius");
            let blur = (br[0] * short + br[1] * me.scale).clamp(0.0, 1000.0);
            let o = udim2(d, sh, "Offset");
            let offset = egui::vec2(o[0] * rect.width() + o[1] * me.scale, o[2] * rect.height() + o[3] * me.scale);
            let sp = udim2(d, sh, "Spread");
            let spread = egui::vec2(sp[0] * rect.width() + sp[1] * me.scale, sp[2] * rect.height() + sp[3] * me.scale);
            let grad = child_of_class(d, sh, "UIGradient").map(|g| Grad::new(d, g, rect));
            let hole_rect = rect.translate(offset).shrink2(spread);
            let spread_max = spread.x.max(spread.y);
            let hole_radii = corner.map(|r| shadow_corner_radius(r, -spread_max));
            let half = blur * 0.5;
            let solid_col = if grad.is_some() { Color32::WHITE } else { rgba(ct, a) };
            let mut mesh = Mesh::default();
            if hole_rect.width() <= 0.0 || hole_rect.height() <= 0.0 {
                mesh.append(fill_rounded_aa_mesh_radii(rect, corner, 0.0, None, egui::TextureId::default(), &|_| solid_col, false));
            } else {
                // Full shadow outside `hole_rect.expand(half)`, clipped to `rect`.
                let outer_hole_r = hole_rect.expand(half);
                let outer_hole_rad = hole_radii.map(|rad| (rad + half).max(0.0));
                let outer_hole_pts = rounded_n_radii(outer_hole_r, outer_hole_rad, 6);
                let base_quad = fill_mesh(
                    &[rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()],
                    &|_| solid_col,
                );
                mesh.append(subtract_convex_from_mesh(base_quad, &outer_hole_pts));
                // Smooth transition rings from `e = +half` (full shadow) inward to `e = -half` (0).
                if half > 0.0 {
                    let steps = 8;
                    let fade_in = |e: f32| -> f32 {
                        let t = ((e + half) / (2.0 * half)).clamp(0.0, 1.0);
                        t * t * (3.0 - 2.0 * t)
                    };
                    let ring = |e: f32| {
                        let r = collapse_inverted(hole_rect.expand(e));
                        let rr = hole_radii.map(|rad| (rad + e).max(0.0));
                        rounded_n_radii(r, rr, 6)
                    };
                    let polys: Vec<(Vec<Pos2>, Color32)> = (0..=steps)
                        .map(|k| {
                            let e = -half + (2.0 * half) * k as f32 / steps as f32;
                            let fa = fade_in(e);
                            let col = if grad.is_some() {
                                let av = (fa * 255.0).round().clamp(0.0, 255.0) as u8;
                                Color32::from_rgba_premultiplied(av, av, av, av)
                            } else {
                                rgba(ct, a * fa)
                            };
                            (ring(e), col)
                        })
                        .collect();
                    let n = polys[0].0.len() as u32;
                    let v0 = mesh.vertices.len() as u32;
                    for (pts, col) in &polys {
                        for p in pts {
                            mesh.vertices.push(Vertex { pos: *p, uv: egui::epaint::WHITE_UV, color: *col });
                        }
                    }
                    for k in 0..steps as u32 {
                        let (ia, ib) = (v0 + k * n, v0 + (k + 1) * n);
                        for i in 0..n {
                            let j = (i + 1) % n;
                            mesh.indices.extend_from_slice(&[ia + i, ib + i, ib + j, ia + i, ib + j, ia + j]);
                        }
                    }
                }
                mesh = clip_mesh_rounded(mesh, rect, corner);
            }
            if let Some(gr) = &grad {
                let col_fn = |p: Pos2| {
                    let (gc, gt) = gr.at(p);
                    rgba([ct[0] * gc[0], ct[1] * gc[1], ct[2] * gc[2]], a * (1.0 - gt))
                };
                mesh = gr.mesh(mesh, &col_fn);
            }
            if !mesh.vertices.is_empty() {
                self.push_item(Shape::Mesh(mesh.into()), me);
            }
        }
    }

    /// Text drop shadows (`UIShadow`, Enabled, Mode Text == 1), drawn under the
    /// text fill in ZIndex order.
    pub(super) fn text_shadows(
        &mut self,
        host: Ref,
        box_rect: Rect,
        pos: Pos2,
        galley: &Arc<egui::Galley>,
        me: &Down,
    ) {
        let d = self.input.doc;
        let mut shadows: Vec<Ref> = children(d, host)
            .into_iter()
            .filter(|c| d.class_of(*c).is_some_and(|k| k == "UIShadow"))
            .filter(|c| boolp(d, *c, "Enabled", true))
            .filter(|c| enum_u32(d.prop(*c, "Mode")).unwrap_or(0) == 1)
            .collect();
        if shadows.is_empty() {
            return;
        }
        shadows.sort_by_key(|c| num(d, *c, "ZIndex", 0.0) as i32);
        let short = box_rect.width().min(box_rect.height());
        for sh in shadows {
            let a = (1.0 - num(d, sh, "Transparency", 0.0)).clamp(0.0, 1.0) * me.alpha;
            if a <= 0.0 {
                continue;
            }
            let c = color(d, sh, "Color", [0.0, 0.0, 0.0]);
            let ct = [c[0] * me.tint[0], c[1] * me.tint[1], c[2] * me.tint[2]];
            let br = udim(d, sh, "BlurRadius");
            let blur = (br[0] * short + br[1] * me.scale).clamp(0.0, 1000.0);
            let o = udim2(d, sh, "Offset");
            let offset = egui::vec2(
                o[0] * box_rect.width() + o[1] * me.scale,
                o[2] * box_rect.height() + o[3] * me.scale,
            );
            let grad = child_of_class(d, sh, "UIGradient").map(|g| GradLut::new(d, g, box_rect));
            let base_pos = pos + offset;
            if blur <= 0.5 {
                let sc = rgba(ct, a);
                let g = match &grad {
                    Some(gl) => recolor_galley(galley, base_pos, None, |p, orig| {
                        let oa = orig.a() as f32 / 255.0;
                        gl.tint(p, rgba(ct, a * oa))
                    }),
                    None => recolor_galley(galley, base_pos, None, |_, orig| {
                        rgba(ct, a * (orig.a() as f32 / 255.0))
                    }),
                };
                self.push_item(Shape::Text(egui::epaint::TextShape::new(base_pos, g, sc)), me);
            } else {
                // Soft multi-tap blur disc matching Gaussian spread of BlurRadius.
                let r = (blur * 0.45).min(24.0);
                let taps = if r > 4.0 { 12usize } else { 6usize };
                let tap_a = (a / (taps as f32 * 0.45).max(1.0)).min(a);
                for k in 0..taps {
                    let frac = (k as f32 + 0.5) / taps as f32;
                    let ang = k as f32 * 2.399_963;
                    let dp = egui::vec2(ang.cos(), ang.sin()) * r * frac.sqrt();
                    let at = base_pos + dp;
                    let sc = rgba(ct, tap_a);
                    let g = match &grad {
                        Some(gl) => recolor_galley(galley, at, None, |p, orig| {
                            let oa = orig.a() as f32 / 255.0;
                            gl.tint(p, rgba(ct, tap_a * oa))
                        }),
                        None => recolor_galley(galley, at, None, |_, orig| {
                            rgba(ct, tap_a * (orig.a() as f32 / 255.0))
                        }),
                    };
                    self.push_item(Shape::Text(egui::epaint::TextShape::new(at, g, sc)), me);
                }
            }
        }
    }

    /// A UIBlur child of `host`: the view behind it, blurred.
    pub(super) fn blur(&mut self, host: Ref, rect: Rect, me: &Down) {
        let d = self.input.doc;
        let Some(b) = children(d, host)
            .into_iter()
            .find(|c| d.class_of(*c).is_some_and(|k| k == "UIBlur"))
        else {
            return;
        };
        if !boolp(d, b, "Enabled", true) || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        // (it shows the 3D view behind it, which changes every frame)
        self.gui.no_cache = Some("uiblur");
        let Some(origin) = self.screen else { return };
        let radius = match enum_u32(d.prop(b, "Strength")).unwrap_or(2) {
            0 => 4.0,
            1 => 8.0,
            _ => 16.0,
        } * me.scale;
        let tint = color(d, b, "Color", [1.0, 1.0, 1.0]);
        let keep = (1.0 - num(d, b, "Transparency", 0.0)).clamp(0.0, 1.0) * me.alpha;
        if keep <= 0.0 {
            return;
        }
        let scene = super::share().scene;
        // What was drawn behind it so far in this GUI.
        let behind: Vec<(Shape, Rect, super::walk::Aff, i32)> = self
            .items
            .iter()
            .filter(|it| it.z <= me.z || !self.global_z)
            .filter(|it| it.shape.visual_bounding_rect().intersects(rect.expand(radius)))
            .map(|it| (it.shape.clone(), it.clip, it.aff, it.z))
            .collect();
        const TAPS: usize = 12;
        for k in 0..TAPS {
            // Golden-angle disc.
            let f = (k as f32 + 0.5) / TAPS as f32;
            let ang = k as f32 * 2.399_963;
            let off = egui::vec2(ang.cos(), ang.sin()) * radius * f.sqrt();
            let a = keep / (k + 1) as f32;
            if let Some((tex, srect)) = scene {
                let s0 = rect.min + origin.to_vec2() + off;
                let s1 = rect.max + origin.to_vec2() + off;
                let uv = Rect::from_min_max(
                    egui::pos2((s0.x - srect.min.x) / srect.width(), (s0.y - srect.min.y) / srect.height()),
                    egui::pos2((s1.x - srect.min.x) / srect.width(), (s1.y - srect.min.y) / srect.height()),
                );
                let c = Color32::from_rgba_unmultiplied(
                    (tint[0] * 255.0) as u8,
                    (tint[1] * 255.0) as u8,
                    (tint[2] * 255.0) as u8,
                    (a * 255.0) as u8,
                );
                let m = quad_mesh(rect, uv, tex, &|_| c, 1);
                self.push_item(Shape::Mesh(m.into()), me);
            }
            for (shape, clip, aff, z) in &behind {
                let mut s = shape.clone();
                s.translate(off);
                fade(&mut s, a, tint);
                self.seq += 1;
                self.items.push(Item {
                    shape: s,
                    clip: clip.intersect(rect),
                    rot_clips: self.gui.rot_clips_arc.clone(),
                    aff: *aff,
                    z: (*z).max(me.z),
                    seq: self.seq,
                    by: self.cur,
                    tess: Default::default(),
                });
            }
        }
    }

    /// 9-sliced Roblox built-in `Frame.Style` / `GuiButton.Style` image helper.
    /// Returns `true` if the texture loaded and was pushed, `false` if the
    /// asset was unavailable so callers can render a crisp vector fallback.
    pub(super) fn nine_slice_texture(
        &mut self,
        file: &str,
        corner_px: f32,
        rect: Rect,
        me: &Down,
        tint_mul: [f32; 3],
    ) -> bool {
        let Some((tex, size)) =
            self.gui.texture(self.ctx, self.input.store, self.input.doc_dir, file)
        else {
            return false;
        };
        let (iw, ih) = (size[0] as f32, size[1] as f32);
        if iw <= 0.0 || ih <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return true;
        }
        let c = (corner_px * me.scale)
            .min(rect.width() * 0.5)
            .min(rect.height() * 0.5);
        let u_slice = (corner_px / iw).min(0.5);
        let v_slice = (corner_px / ih).min(0.5);
        let a = (me.alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        let col = Color32::from_rgba_unmultiplied(
            (me.tint[0] * tint_mul[0] * 255.0).round().clamp(0.0, 255.0) as u8,
            (me.tint[1] * tint_mul[1] * 255.0).round().clamp(0.0, 255.0) as u8,
            (me.tint[2] * tint_mul[2] * 255.0).round().clamp(0.0, 255.0) as u8,
            a,
        );
        let xs = [rect.min.x, rect.min.x + c, rect.max.x - c, rect.max.x];
        let ys = [rect.min.y, rect.min.y + c, rect.max.y - c, rect.max.y];
        let us = [0.0, u_slice, 1.0 - u_slice, 1.0];
        let vs = [0.0, v_slice, 1.0 - v_slice, 1.0];
        let mut mesh = egui::epaint::Mesh::with_texture(tex);
        for j in 0..3 {
            for i in 0..3 {
                let r = Rect::from_min_max(
                    egui::pos2(xs[i], ys[j]),
                    egui::pos2(xs[i + 1], ys[j + 1]),
                );
                if r.width() <= 0.0 || r.height() <= 0.0 {
                    continue;
                }
                let uv = Rect::from_min_max(
                    egui::pos2(us[i], vs[j]),
                    egui::pos2(us[i + 1], vs[j + 1]),
                );
                mesh.add_rect_with_uv(r, uv, col);
            }
        }
        self.push_item(Shape::Mesh(mesh.into()), me);
        true
    }

    /// Frame.Style ChatBlue (1) / RobloxSquare (2) / RobloxRound (3) /
    /// ChatGreen (4) / ChatRed (5) / DropShadow (6): 9-sliced built-in UI textures.
    pub(super) fn styled_frame(&mut self, style: u32, rect: Rect, me: &Down) {
        let (file, corner_px, fallback_col, fallback_alpha, fallback_r) = match style {
            2 => ("rbxasset://textures/ui/blackBkg_square.png", 7.0, [0.0, 0.0, 0.0], 179.0 / 255.0, 0.0),
            3 => ("rbxasset://textures/ui/blackBkg_round.png", 7.0, [0.0, 0.0, 0.0], 179.0 / 255.0, 8.0),
            4 => ("rbxasset://textures/ui/dialog_green.png", 10.0, [0.18, 0.55, 0.25], 0.90, 6.0),
            5 => ("rbxasset://textures/ui/dialog_red.png", 10.0, [0.65, 0.18, 0.18], 0.90, 6.0),
            6 => ("rbxasset://textures/ui/newBkg_square.png", 10.0, [50.0 / 255.0; 3], 179.0 / 255.0, 0.0),
            _ => ("rbxasset://textures/ui/dialog_blue.png", 10.0, [0.16, 0.42, 0.72], 0.90, 6.0),
        };
        if self.nine_slice_texture(file, corner_px, rect, me, [1.0, 1.0, 1.0]) {
            return;
        }
        // Fallback when Studio UI textures aren't present on disk (e.g. headless tests).
        let draw_rect = if style == 6 { rect.shrink(6.0 * me.scale) } else { rect };
        if draw_rect.width() <= 0.0 || draw_rect.height() <= 0.0 {
            return;
        }
        let col = rgba(
            [
                fallback_col[0] * me.tint[0],
                fallback_col[1] * me.tint[1],
                fallback_col[2] * me.tint[2],
            ],
            fallback_alpha * me.alpha,
        );
        self.push_item(
            Shape::rect_filled(draw_rect, fallback_r * me.scale, col),
            me,
        );
    }

    /// GuiButton.Style RobloxButtonDefault (1) / RobloxButton (2) /
    /// RobloxRoundButton (3) / RobloxRoundDefaultButton (4) /
    /// RobloxRoundDropdownButton (5).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn styled_button(
        &mut self,
        style: u32,
        rect: Rect,
        active: bool,
        selected: bool,
        hovered: bool,
        pressed: bool,
        me: &Down,
    ) {
        let (file, corner_px, fallback_col, fallback_r) = match style {
            1 => (
                if !active {
                    "rbxasset://textures/ui/btn_greyTransp.png"
                } else if hovered || pressed {
                    "rbxasset://textures/ui/btn_redGlow.png"
                } else {
                    "rbxasset://textures/ui/btn_red.png"
                },
                8.0,
                if !active {
                    [0.52, 0.52, 0.52]
                } else if hovered || pressed {
                    [0.88, 0.24, 0.24]
                } else {
                    [0.74, 0.16, 0.16]
                },
                4.0,
            ),
            2 => (
                if !active {
                    "rbxasset://textures/ui/btn_greyTransp.png"
                } else if selected {
                    "rbxasset://textures/ui/btn_red.png"
                } else if hovered || pressed {
                    "rbxasset://textures/ui/btn_white.png"
                } else {
                    "rbxasset://textures/ui/btn_grey.png"
                },
                8.0,
                if !active {
                    [0.52, 0.52, 0.52]
                } else if selected {
                    [0.74, 0.16, 0.16]
                } else if hovered || pressed {
                    [0.88, 0.88, 0.88]
                } else {
                    [0.45, 0.45, 0.45]
                },
                4.0,
            ),
            3 => (
                if active && hovered && !pressed {
                    "rbxasset://textures/ui/btn_newGreyGlow.png"
                } else {
                    "rbxasset://textures/ui/btn_newGrey.png"
                },
                7.0,
                [132.0 / 255.0; 3],
                4.0,
            ),
            4 => (
                if !active {
                    "rbxasset://textures/ui/btn_newGrey.png"
                } else if hovered && !pressed {
                    "rbxasset://textures/ui/btn_newBlueGlow.png"
                } else {
                    "rbxasset://textures/ui/btn_newBlue.png"
                },
                7.0,
                if !active {
                    [132.0 / 255.0; 3]
                } else {
                    [90.0 / 255.0, 142.0 / 255.0, 233.0 / 255.0]
                },
                4.0,
            ),
            5 => (
                if !active {
                    "rbxasset://textures/ui/btn_newGrey.png"
                } else if hovered && !pressed {
                    "rbxasset://textures/ui/btn_newWhiteGlow.png"
                } else {
                    "rbxasset://textures/ui/btn_newWhite.png"
                },
                7.0,
                if !active { [132.0 / 255.0; 3] } else { [0.95, 0.95, 0.95] },
                4.0,
            ),
            _ => return,
        };
        let mul = if pressed { [0.85, 0.85, 0.85] } else { [1.0, 1.0, 1.0] };
        if self.nine_slice_texture(file, corner_px, rect, me, mul) {
            return;
        }
        let draw_rect = rect.shrink(2.0 * me.scale);
        if draw_rect.width() <= 0.0 || draw_rect.height() <= 0.0 {
            return;
        }
        let col = rgba(
            [
                fallback_col[0] * mul[0] * me.tint[0],
                fallback_col[1] * mul[1] * me.tint[1],
                fallback_col[2] * mul[2] * me.tint[2],
            ],
            me.alpha,
        );
        self.push_item(
            Shape::rect_filled(draw_rect, fallback_r * me.scale, col),
            me,
        );
    }

    /// Draws all visible `Path2D` children of `host` (with Bezier subdivision,
    /// anti-aliased thick ribbon with round joins/caps, and optional child `UIGradient`).
    pub(super) fn paths2d(&mut self, host: Ref, rect: Rect, me: &Down) {
        let d = self.input.doc;
        let mut paths: Vec<Ref> = children(d, host)
            .into_iter()
            .filter(|c| d.class_of(*c).is_some_and(|k| k == "Path2D"))
            .filter(|c| boolp(d, *c, "Visible", true))
            .collect();
        if paths.is_empty() {
            return;
        }
        paths.sort_by_key(|c| num(d, *c, "ZIndex", 1.0) as i32);
        let feather = 1.0 / self.ctx.pixels_per_point().max(1e-3);
        for p2d in paths {
            let pts_data = {
                let sh = super::share();
                sh.path2d.get(&p2d).cloned()
            };
            let Some(pts_data) = pts_data else { continue };
            if pts_data.len() < 2 {
                continue;
            }
            let tr = num(d, p2d, "Transparency", 0.0).clamp(0.0, 1.0);
            let a = (1.0 - tr) * me.alpha;
            let thickness = num(d, p2d, "Thickness", 1.0) * me.scale;
            if a <= 0.0 || thickness <= 0.0 {
                continue;
            }
            let closed = boolp(d, p2d, "Closed", false);
            let col3 = color(d, p2d, "Color3", [0.0, 0.0, 0.0]);
            let ct = [col3[0] * me.tint[0], col3[1] * me.tint[1], col3[2] * me.tint[2]];
            let grad = child_of_class(d, p2d, "UIGradient").map(|g| Grad::new(d, g, rect));

            let resolve_pos = |u: [f32; 4]| {
                Pos2::new(
                    rect.min.x + u[0] * rect.width() + u[1] * me.scale,
                    rect.min.y + u[2] * rect.height() + u[3] * me.scale,
                )
            };
            let resolve_tan = |u: [f32; 4]| {
                egui::vec2(
                    u[0] * rect.width() + u[1] * me.scale,
                    u[2] * rect.height() + u[3] * me.scale,
                )
            };
            let seg_count = if closed { pts_data.len() } else { pts_data.len() - 1 };
            let mut poly: Vec<Pos2> = Vec::with_capacity(seg_count * 16);
            for i in 0..seg_count {
                let p0 = &pts_data[i];
                let p1 = &pts_data[(i + 1) % pts_data.len()];
                let a_pt = resolve_pos(p0.pos);
                let b_pt = resolve_pos(p1.pos);
                let rt = resolve_tan(p0.right);
                let lt = resolve_tan(p1.left);
                if i == 0 {
                    poly.push(a_pt);
                }
                let rt_z = rt.length_sq() < 1e-6;
                let lt_z = lt.length_sq() < 1e-6;
                if rt_z && lt_z {
                    poly.push(b_pt);
                } else if rt_z {
                    subdivide_quad(a_pt, b_pt + lt, b_pt, 0, &mut poly);
                } else if lt_z {
                    subdivide_quad(a_pt, a_pt + rt, b_pt, 0, &mut poly);
                } else {
                    subdivide_cubic(a_pt, a_pt + rt, b_pt + lt, b_pt, 0, &mut poly);
                }
            }
            if poly.len() < 2 {
                continue;
            }
            let base_col = if grad.is_some() { Color32::WHITE } else { rgba(ct, a) };
            let mut mesh = tessellate_polyline_aa(&poly, closed, thickness, feather, base_col);
            if let Some(gr) = &grad {
                let col_fn = |p: Pos2| {
                    let (gc, gt) = gr.at(p);
                    rgba([ct[0] * gc[0], ct[1] * gc[1], ct[2] * gc[2]], a * (1.0 - gt))
                };
                mesh = gr.mesh(mesh, &col_fn);
            }
            if !mesh.indices.is_empty() {
                let mut at = *me;
                if self.global_z {
                    at.z = num(d, p2d, "ZIndex", 1.0) as i32;
                }
                self.push_item(Shape::Mesh(mesh.into()), &at);
            }
        }
    }

    /// Offscreen CPU compositing for `CanvasGroup`: renders all child shapes at
    /// full opacity into a single premultiplied RGBA buffer, applies exact
    /// per-pixel `UICorner` SDF masking, and emits one textured quad modulated
    /// by `GroupColor3`, `GroupTransparency`, and optional `UIGradient`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn composite_canvas_group(
        &mut self,
        r: Ref,
        rect: Rect,
        corner: [f32; 4],
        group_color: [f32; 3],
        group_t: f32,
        gradient: Option<Ref>,
        mut sub_items: Vec<Item>,
        me: &Down,
    ) {
        let d = self.input.doc;
        let ppp = self.ctx.pixels_per_point().max(1.0);
        let max_side = rect.width().max(rect.height()).max(1.0);
        let scale_px = ppp.min(1024.0 / max_side).max(0.25);
        let bw = (rect.width() * scale_px).ceil().clamp(1.0, 1024.0) as usize;
        let bh = (rect.height() * scale_px).ceil().clamp(1.0, 1024.0) as usize;
        let sx = bw as f32 / rect.width().max(1e-3);
        let sy = bh as f32 / rect.height().max(1e-3);

        if self.global_z {
            sub_items.sort_by_key(|it| (it.z, it.seq));
        }

        let font_tex_size = self.ctx.fonts(|f| f.font_image_size());
        let mut tess = egui::epaint::Tessellator::new(
            ppp,
            egui::epaint::TessellationOptions::default(),
            font_tex_size,
            vec![],
        );
        let mut meshes: Vec<Mesh> = Vec::with_capacity(sub_items.len());
        for it in &sub_items {
            let clip_r = it.clip.intersect(rect);
            if clip_r.width() <= 0.0 || clip_r.height() <= 0.0 {
                continue;
            }
            let prims = tess.tessellate_shapes(vec![egui::epaint::ClippedShape {
                clip_rect: Rect::EVERYTHING,
                shape: it.shape.clone(),
            }]);
            for cp in prims {
                let egui::epaint::Primitive::Mesh(mut m) = cp.primitive else { continue };
                if !it.aff.is_id() {
                    for v in &mut m.vertices {
                        v.pos = it.aff.apply(v.pos);
                    }
                }
                let mut m = clip_mesh(m, clip_r);
                if let Some(planes) = &it.rot_clips {
                    m = clip_mesh_planes(m, planes);
                }
                if !m.indices.is_empty() {
                    meshes.push(m);
                }
            }
        }

        let a = (1.0 - group_t).clamp(0.0, 1.0) * me.alpha;
        let tint = [
            group_color[0] * me.tint[0],
            group_color[1] * me.tint[1],
            group_color[2] * me.tint[2],
        ];

        // True GPU offscreen compositing for ScreenGui CanvasGroups whenever a
        // wgpu RenderState is available: handles ViewportFrame, VideoFrame,
        // nested CanvasGroups, UICorner SDF masking, and up to 4096 px targets
        // with atomic group-alpha blending and zero CPU rasterization.
        if self.screen.is_some() {
            if let Some(rs) = self.input.render_state {
                if let Some(old) = self.gui.canvas_groups.remove(&r) {
                    self.gui.canvas_group_cpu.remove(&old.id());
                }
                let max_dim = rs.device.limits().max_texture_dimension_2d.min(4096) as f32;
                let gw = (rect.width() * ppp).ceil().clamp(1.0, max_dim) as u32;
                let gh = (rect.height() * ppp).ceil().clamp(1.0, max_dim) as u32;
                let clamped = clamp_corner_radii(rect, corner);
                let dynamic = meshes.iter().any(|m| match m.texture_id {
                    egui::TextureId::User(_) => self
                        .gui
                        .gpu_canvas_by_tex
                        .get(&m.texture_id)
                        .and_then(|c| self.gui.gpu_canvas_groups.get(c))
                        .map_or(true, |t| t.job.dynamic),
                    _ => false,
                });
                let arc_meshes: Vec<Arc<Mesh>> = meshes.into_iter().map(Arc::new).collect();
                let tex_id = match self.gui.gpu_canvas_groups.get_mut(&r) {
                    Some(t) if t.size == [gw, gh] => {
                        t.update_job(rect, clamped, arc_meshes, dynamic);
                        t.tex_id
                    }
                    _ => {
                        if let Some(old) = self.gui.gpu_canvas_groups.remove(&r) {
                            self.gui.gpu_canvas_by_tex.remove(&old.tex_id);
                        }
                        let target = super::canvas_gpu::GpuCanvasTarget::new(
                            rs,
                            [gw, gh],
                            rect,
                            clamped,
                            arc_meshes,
                            dynamic,
                        );
                        let id = target.tex_id;
                        self.gui.gpu_canvas_groups.insert(r, target);
                        self.gui.gpu_canvas_by_tex.insert(id, r);
                        id
                    }
                };
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                let mesh = match gradient {
                    Some(g) => {
                        let gr = Grad::new(d, g, rect);
                        let col_fn = |p: Pos2| {
                            let (gc, gt) = gr.at(p);
                            rgba([tint[0] * gc[0], tint[1] * gc[1], tint[2] * gc[2]], a * (1.0 - gt))
                        };
                        gr.mesh(quad_mesh(rect, uv, tex_id, &|_| Color32::WHITE, 1), &col_fn)
                    }
                    None => quad_mesh(rect, uv, tex_id, &|_| rgba(tint, a), 1),
                };
                self.push_item(Shape::Mesh(mesh.into()), me);
                return;
            }
        }

        // GPU-only textures (e.g. live `ViewportFrame` targets registered via
        // `TextureId::User`) have no CPU pixel mirror and update in-place on
        // the GPU without re-walking the GUI. Emit the clipped meshes directly
        // with the group's corner mask, tint, transparency, and UIGradient so
        // live GPU textures stay animated and transparent instead of turning
        // into solid colour quads.
        let has_gpu_only_tex = meshes.iter().any(|m| {
            m.texture_id != egui::TextureId::Managed(0)
                && !self
                    .gui
                    .tex_to_id
                    .get(&m.texture_id)
                    .is_some_and(|id| self.gui.images_cpu.contains_key(id))
                && !self.gui.canvas_group_cpu.contains_key(&m.texture_id)
        });
        if has_gpu_only_tex {
            if let Some(old) = self.gui.canvas_groups.remove(&r) {
                self.gui.canvas_group_cpu.remove(&old.id());
            }
            if a <= 1e-4 {
                return;
            }
            let has_corner = corner.iter().any(|&rad| rad >= 0.5);
            let grad = gradient.map(|g| Grad::new(d, g, rect));
            for mut m in meshes {
                if has_corner {
                    m = clip_mesh_rounded(m, rect, corner);
                    if m.indices.is_empty() {
                        continue;
                    }
                }
                let m = match &grad {
                    Some(gr) => gr.modulate_mesh(m, tint, a),
                    None => {
                        for v in &mut m.vertices {
                            v.color = Color32::from_rgba_premultiplied(
                                (v.color.r() as f32 * tint[0] * a).round().clamp(0.0, 255.0) as u8,
                                (v.color.g() as f32 * tint[1] * a).round().clamp(0.0, 255.0) as u8,
                                (v.color.b() as f32 * tint[2] * a).round().clamp(0.0, 255.0) as u8,
                                (v.color.a() as f32 * a).round().clamp(0.0, 255.0) as u8,
                            );
                        }
                        m
                    }
                };
                self.push_item(Shape::Mesh(m.into()), me);
            }
            return;
        }

        let mut pixels = vec![Color32::TRANSPARENT; bw * bh];
        let mut font_img_cache: Option<egui::ColorImage> = None;

        for m in &meshes {
            let is_font = m.texture_id == egui::TextureId::Managed(0);
            let img_ref: Option<&egui::ColorImage> = if is_font {
                let has_non_white = m.vertices.iter().any(|v| v.uv != egui::epaint::WHITE_UV);
                if has_non_white {
                    Some(font_img_cache.get_or_insert_with(|| self.ctx.fonts(|f| f.image())))
                } else {
                    None
                }
            } else {
                self.gui
                    .tex_to_id
                    .get(&m.texture_id)
                    .and_then(|id| self.gui.images_cpu.get(id))
                    .or_else(|| self.gui.canvas_group_cpu.get(&m.texture_id))
                    .map(|arc| arc.as_ref())
            };
            rasterize_mesh_premul(m, rect.min, sx, sy, bw, bh, img_ref, &mut pixels);
        }

        // Apply per-pixel anti-aliased UICorner SDF mask to the composited buffer.
        if corner.iter().any(|&rad| rad >= 0.5) {
            let clamped = clamp_corner_radii(rect, corner);
            let px_per_pt = sx.min(sy);
            for py in 0..bh {
                let wy = rect.min.y + (py as f32 + 0.5) / sy;
                for px in 0..bw {
                    let wx = rect.min.x + (px as f32 + 0.5) / sx;
                    let sdf = rounded_rect_sdf(rect, clamped, Pos2::new(wx, wy));
                    if sdf >= 0.5 / px_per_pt {
                        pixels[py * bw + px] = Color32::TRANSPARENT;
                    } else if sdf > -0.5 / px_per_pt {
                        let cov = (0.5 - sdf * px_per_pt).clamp(0.0, 1.0);
                        let p = pixels[py * bw + px];
                        pixels[py * bw + px] = Color32::from_rgba_premultiplied(
                            (p.r() as f32 * cov).round() as u8,
                            (p.g() as f32 * cov).round() as u8,
                            (p.b() as f32 * cov).round() as u8,
                            (p.a() as f32 * cov).round() as u8,
                        );
                    }
                }
            }
        }

        let img = egui::ColorImage::new([bw, bh], pixels);
        let cpu_img = Arc::new(img.clone());
        let tex_id = match self.gui.canvas_groups.get_mut(&r) {
            Some(h) => {
                h.set(img, egui::TextureOptions::LINEAR);
                h.id()
            }
            None => {
                let h = self.ctx.load_texture(
                    format!("canvas-group:{r:?}"),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                let id = h.id();
                self.gui.canvas_groups.insert(r, h);
                id
            }
        };
        self.gui.canvas_group_cpu.insert(tex_id, cpu_img);

        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let mesh = match gradient {
            Some(g) => {
                let gr = Grad::new(d, g, rect);
                let col_fn = |p: Pos2| {
                    let (gc, gt) = gr.at(p);
                    rgba([tint[0] * gc[0], tint[1] * gc[1], tint[2] * gc[2]], a * (1.0 - gt))
                };
                gr.mesh(quad_mesh(rect, uv, tex_id, &|_| Color32::WHITE, 1), &col_fn)
            }
            None => quad_mesh(rect, uv, tex_id, &|_| rgba(tint, a), 1),
        };
        self.push_item(Shape::Mesh(mesh.into()), me);
    }

    fn push_item(&mut self, shape: Shape, dn: &Down) {
        self.seq += 1;
        self.items.push(Item { shape, clip: dn.clip, rot_clips: self.gui.rot_clips_arc.clone(), aff: dn.aff, z: dn.z, seq: self.seq, by: self.cur, tess: Default::default() });
    }
}

fn subdivide_quad(p0: Pos2, c: Pos2, p1: Pos2, depth: u32, out: &mut Vec<Pos2>) {
    let mid_chord = Pos2::new((p0.x + p1.x) * 0.5, (p0.y + p1.y) * 0.5);
    let mid_curve = Pos2::new(
        0.25 * p0.x + 0.5 * c.x + 0.25 * p1.x,
        0.25 * p0.y + 0.5 * c.y + 0.25 * p1.y,
    );
    if depth >= 7 || (mid_curve - mid_chord).length_sq() <= 0.12 {
        out.push(p1);
        return;
    }
    let q0 = Pos2::new((p0.x + c.x) * 0.5, (p0.y + c.y) * 0.5);
    let q1 = Pos2::new((c.x + p1.x) * 0.5, (c.y + p1.y) * 0.5);
    let m = Pos2::new((q0.x + q1.x) * 0.5, (q0.y + q1.y) * 0.5);
    subdivide_quad(p0, q0, m, depth + 1, out);
    subdivide_quad(m, q1, p1, depth + 1, out);
}

fn subdivide_cubic(p0: Pos2, c1: Pos2, c2: Pos2, p1: Pos2, depth: u32, out: &mut Vec<Pos2>) {
    let d1 = dist_point_to_line_sq(c1, p0, p1);
    let d2 = dist_point_to_line_sq(c2, p0, p1);
    if depth >= 7 || d1.max(d2) <= 0.12 {
        out.push(p1);
        return;
    }
    let avg = |a: Pos2, b: Pos2| Pos2::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5);
    let m01 = avg(p0, c1);
    let m12 = avg(c1, c2);
    let m23 = avg(c2, p1);
    let m012 = avg(m01, m12);
    let m123 = avg(m12, m23);
    let m = avg(m012, m123);
    subdivide_cubic(p0, m01, m012, m, depth + 1, out);
    subdivide_cubic(m, m123, m23, p1, depth + 1, out);
}

fn dist_point_to_line_sq(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let l2 = ab.length_sq();
    if l2 < 1e-6 {
        return (p - a).length_sq();
    }
    let cross = ab.x * (p.y - a.y) - ab.y * (p.x - a.x);
    (cross * cross) / l2
}

/// Tessellates a polyline into an anti-aliased thick ribbon with round joins and caps.
fn tessellate_polyline_aa(
    pts: &[Pos2],
    closed: bool,
    thickness: f32,
    feather: f32,
    col: Color32,
) -> Mesh {
    let mut m = Mesh::default();
    if pts.len() < 2 || thickness <= 0.0 {
        return m;
    }
    let half = thickness * 0.5;
    let f = feather.max(0.0);
    let (inner_r, outer_r, draw_col) = if f > 0.0 && thickness < f {
        (0.0, f * 0.5, col.gamma_multiply((thickness / f).clamp(0.0, 1.0)))
    } else {
        ((half - f * 0.5).max(0.0), half + f * 0.5, col)
    };
    let segs = if closed { pts.len() } else { pts.len() - 1 };
    for i in 0..segs {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let d = b - a;
        let len = d.length();
        if len < 1e-4 {
            continue;
        }
        let n = egui::vec2(-d.y / len, d.x / len);
        let base = m.vertices.len() as u32;
        if f > 0.0 {
            let offsets = [
                (-outer_r, Color32::TRANSPARENT),
                (-inner_r, draw_col),
                (inner_r, draw_col),
                (outer_r, Color32::TRANSPARENT),
            ];
            for &(off, c) in &offsets {
                m.vertices.push(Vertex { pos: a + n * off, uv: egui::epaint::WHITE_UV, color: c });
            }
            for &(off, c) in &offsets {
                m.vertices.push(Vertex { pos: b + n * off, uv: egui::epaint::WHITE_UV, color: c });
            }
            for k in 0..3u32 {
                let a0 = base + k;
                let a1 = base + k + 1;
                let b0 = base + 4 + k;
                let b1 = base + 4 + k + 1;
                m.indices.extend_from_slice(&[a0, a1, b1, a0, b1, b0]);
            }
        } else {
            m.vertices.extend_from_slice(&[
                Vertex { pos: a - n * half, uv: egui::epaint::WHITE_UV, color: draw_col },
                Vertex { pos: a + n * half, uv: egui::epaint::WHITE_UV, color: draw_col },
                Vertex { pos: b + n * half, uv: egui::epaint::WHITE_UV, color: draw_col },
                Vertex { pos: b - n * half, uv: egui::epaint::WHITE_UV, color: draw_col },
            ]);
            m.indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }
    // Round joins & caps at vertices when thickness > 1.5 px so curves look smooth.
    if half > 0.75 {
        let cap_steps = corner_segments(half).clamp(6, 16);
        let step_ang = std::f32::consts::TAU / cap_steps as f32;
        for &p in pts {
            let center_i = m.vertices.len() as u32;
            m.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color: draw_col });
            let ring_base = m.vertices.len() as u32;
            for k in 0..cap_steps {
                let a = k as f32 * step_ang;
                let u = egui::vec2(a.cos(), a.sin());
                m.vertices.push(Vertex { pos: p + u * inner_r, uv: egui::epaint::WHITE_UV, color: draw_col });
                m.vertices.push(Vertex { pos: p + u * outer_r, uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
            }
            let cs = cap_steps as u32;
            for k in 0..cs {
                let kn = (k + 1) % cs;
                let i0 = ring_base + k * 2;
                let i1 = ring_base + kn * 2;
                m.indices.extend_from_slice(&[center_i, i0, i1]);
                m.indices.extend_from_slice(&[i0, i0 + 1, i1 + 1, i0, i1 + 1, i1]);
            }
        }
    }
    m
}

/// CPU triangle rasterizer into a premultiplied RGBA8 buffer (for `CanvasGroup`).
#[allow(clippy::too_many_arguments)]
fn rasterize_mesh_premul(
    m: &Mesh,
    origin: Pos2,
    sx: f32,
    sy: f32,
    bw: usize,
    bh: usize,
    tex: Option<&egui::ColorImage>,
    dst: &mut [Color32],
) {
    let to_px = |p: Pos2| Pos2::new((p.x - origin.x) * sx, (p.y - origin.y) * sy);
    let sample_tex = |uv: Pos2, img: &egui::ColorImage| -> [f32; 4] {
        let [tw, th] = img.size;
        if tw == 0 || th == 0 {
            return [1.0; 4];
        }
        let fx = (uv.x.clamp(0.0, 1.0) * (tw - 1) as f32).clamp(0.0, (tw - 1) as f32);
        let fy = (uv.y.clamp(0.0, 1.0) * (th - 1) as f32).clamp(0.0, (th - 1) as f32);
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(tw - 1);
        let y1 = (y0 + 1).min(th - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let p00 = img.pixels[y0 * tw + x0].to_array();
        let p10 = img.pixels[y0 * tw + x1].to_array();
        let p01 = img.pixels[y1 * tw + x0].to_array();
        let p11 = img.pixels[y1 * tw + x1].to_array();
        let mut out = [0.0f32; 4];
        for c in 0..4 {
            let a = p00[c] as f32 + (p10[c] as f32 - p00[c] as f32) * tx;
            let b = p01[c] as f32 + (p11[c] as f32 - p01[c] as f32) * tx;
            out[c] = (a + (b - a) * ty) / 255.0;
        }
        out
    };
    for tri in m.indices.chunks_exact(3) {
        let (Some(v0), Some(v1), Some(v2)) = (
            m.vertices.get(tri[0] as usize),
            m.vertices.get(tri[1] as usize),
            m.vertices.get(tri[2] as usize),
        ) else { continue };
        let p0 = to_px(v0.pos);
        let p1 = to_px(v1.pos);
        let p2 = to_px(v2.pos);
        let area = (p1.x - p0.x) * (p2.y - p0.y) - (p1.y - p0.y) * (p2.x - p0.x);
        if area.abs() < 1e-6 {
            continue;
        }
        let inv_area = 1.0 / area;
        let min_x = (p0.x.min(p1.x).min(p2.x).floor() as isize).clamp(0, bw as isize - 1) as usize;
        let max_x = (p0.x.max(p1.x).max(p2.x).ceil() as isize).clamp(0, bw as isize - 1) as usize;
        let min_y = (p0.y.min(p1.y).min(p2.y).floor() as isize).clamp(0, bh as isize - 1) as usize;
        let max_y = (p0.y.max(p1.y).max(p2.y).ceil() as isize).clamp(0, bh as isize - 1) as usize;
        let c0 = v0.color.to_array().map(|b| b as f32 / 255.0);
        let c1 = v1.color.to_array().map(|b| b as f32 / 255.0);
        let c2 = v2.color.to_array().map(|b| b as f32 / 255.0);
        let use_tex = tex.is_some()
            && !(v0.uv == egui::epaint::WHITE_UV
                && v1.uv == egui::epaint::WHITE_UV
                && v2.uv == egui::epaint::WHITE_UV);
        for py in min_y..=max_y {
            let y = py as f32 + 0.5;
            for px in min_x..=max_x {
                let x = px as f32 + 0.5;
                let w0 = ((p1.x - x) * (p2.y - y) - (p1.y - y) * (p2.x - x)) * inv_area;
                let w1 = ((p2.x - x) * (p0.y - y) - (p2.y - y) * (p0.x - x)) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                let mut sr = c0[0] * w0 + c1[0] * w1 + c2[0] * w2;
                let mut sg = c0[1] * w0 + c1[1] * w1 + c2[1] * w2;
                let mut sb = c0[2] * w0 + c1[2] * w1 + c2[2] * w2;
                let mut sa = c0[3] * w0 + c1[3] * w1 + c2[3] * w2;
                if use_tex {
                    let uv = Pos2::new(
                        v0.uv.x * w0 + v1.uv.x * w1 + v2.uv.x * w2,
                        v0.uv.y * w0 + v1.uv.y * w1 + v2.uv.y * w2,
                    );
                    let tc = sample_tex(uv, tex.unwrap());
                    sr *= tc[0];
                    sg *= tc[1];
                    sb *= tc[2];
                    sa *= tc[3];
                }
                if sa <= 1e-4 {
                    continue;
                }
                let idx = py * bw + px;
                let d = dst[idx].to_array();
                let inv_a = 1.0 - sa.clamp(0.0, 1.0);
                dst[idx] = Color32::from_rgba_premultiplied(
                    ((sr * 255.0 + d[0] as f32 * inv_a).round()).clamp(0.0, 255.0) as u8,
                    ((sg * 255.0 + d[1] as f32 * inv_a).round()).clamp(0.0, 255.0) as u8,
                    ((sb * 255.0 + d[2] as f32 * inv_a).round()).clamp(0.0, 255.0) as u8,
                    ((sa * 255.0 + d[3] as f32 * inv_a).round()).clamp(0.0, 255.0) as u8,
                );
            }
        }
    }
}

/// A shape's colours times `a` (premultiplied) and a tint.
fn fade(s: &mut Shape, a: f32, tint: [f32; 3]) {
    let f = |c: Color32| {
        Color32::from_rgba_premultiplied(
            (c.r() as f32 * a * tint[0]) as u8,
            (c.g() as f32 * a * tint[1]) as u8,
            (c.b() as f32 * a * tint[2]) as u8,
            (c.a() as f32 * a) as u8,
        )
    };
    match s {
        Shape::Mesh(m) => {
            let m = std::sync::Arc::make_mut(m);
            for v in &mut m.vertices {
                v.color = f(v.color);
            }
        }
        Shape::Text(t) => t.opacity_factor *= a,
        Shape::Vec(v) => v.iter_mut().for_each(|s| fade(s, a, tint)),
        Shape::Path(p) => {
            p.fill = f(p.fill);
            p.stroke.color = egui::epaint::ColorMode::Solid(match p.stroke.color {
                egui::epaint::ColorMode::Solid(c) => f(c),
                _ => Color32::TRANSPARENT,
            });
        }
        _ => {}
    }
}
