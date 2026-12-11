//! HandleAdornments, Handles and ArcHandles drawn over the 3D view while
//! playing (the scripts hit-test them in crates/rustudio-engine/src/domains/gui_input.luau, with
//! the same geometry): boxes / images / pyramids / cylinders / cones as
//! their faces, spheres as discs, lines as segments, in Color3 at
//! Transparency; Handles a sphere per face (half size + 2 studs out);
//! ArcHandles three rings of radius |half size| + 2 with two spheres each,
//! X red, Y green, Z blue (Studio's look, an offline Studio screenshot 2026-11-08).
//! Drawn over the world without depth (Studio draws AlwaysOnTop ones so;
//! the others it depth-tests).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use egui::{Pos2, Shape, Stroke};
use glam::{Mat3, Vec3};

use super::*;
use rustudio_core::math::Xform;
use rustudio_render::scene::{vec3_of, xform_of};

const HANDLE_R: f32 = 0.55;
const HANDLE_HIT_SLOP_TOUCH: f32 = 28.0;
const HANDLE_HIT_SLOP_MOUSE: f32 = 12.0;

/// Recorded 2D screen-space geometry for visible `Handles` and `ArcHandles`
/// drawn in the most recent `Gui::draw_adornments` call, enabling synchronous
/// frame-1 touch/click hit testing without giant bounding-box false positives.
#[derive(Default)]
struct HandleAdornHits {
    /// 2D screen segments `(a, b, half_width)` for `Handles` shafts/cones and
    /// `ArcHandles` ring polylines.
    segments: Vec<(Pos2, Pos2, f32)>,
    /// 2D screen discs `(center, radius)` for `Handles` resize spheres / tips
    /// and `ArcHandles` grab spheres.
    discs: Vec<(Pos2, f32)>,
    /// Tight per-cone screen rects for individual `Handles` movement arrowheads.
    rects: Vec<Rect>,
}

impl HandleAdornHits {
    fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.discs.is_empty() && self.rects.is_empty()
    }

    fn hit_test(&self, p: Pos2, slop: f32) -> bool {
        for &(center, radius) in &self.discs {
            let r = radius + slop;
            if (p - center).length_sq() <= r * r {
                return true;
            }
        }
        for &(a, b, half_w) in &self.segments {
            let r = half_w + slop;
            if point_to_segment_dist_sq(p, a, b) <= r * r {
                return true;
            }
        }
        for rect in &self.rects {
            if rect.expand(slop).contains(p) {
                return true;
            }
        }
        false
    }
}

fn handle_hits_map() -> &'static Mutex<HashMap<usize, HandleAdornHits>> {
    static MAP: OnceLock<Mutex<HashMap<usize, HandleAdornHits>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

#[inline]
fn point_to_segment_dist_sq(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-6 {
        return (p - a).length_sq();
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let closest = a + ab * t;
    (p - closest).length_sq()
}

#[inline]
fn seg_intersects_rect(a: Pos2, b: Pos2, rect: Rect) -> bool {
    Rect::from_two_pos(a, b).intersects(rect)
}

pub(super) fn is_adornment(class: &str) -> bool {
    doc::is_a(class, "HandleAdornment")
        || doc::is_a(class, "HandlesBase")
        || matches!(
            class,
            "SelectionBox"
                | "SelectionSphere"
                | "SelectionPartLasso"
                | "SelectionPointLasso"
                | "SurfaceSelection"
                | "FloorWire"
        )
}

fn adorn_rgb(d: &Document, a: Ref, key_c3: &str, key_bc: &str, default: [f32; 3]) -> [f32; 3] {
    match d.prop(a, key_c3) {
        Some(Variant::Color3(c)) => [c.r, c.g, c.b],
        Some(Variant::Color3uint8(c)) => [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0],
        _ => match d.prop(a, key_bc) {
            Some(Variant::BrickColor(b)) => {
                let u = b.to_color3uint8();
                [u.r as f32 / 255.0, u.g as f32 / 255.0, u.b as f32 / 255.0]
            }
            _ => default,
        },
    }
}

fn humanoid_origin(d: &Document, a: Ref) -> Option<Vec3> {
    let hum = match d.prop(a, "Humanoid") {
        Some(Variant::Ref(r)) if d.exists(r) => r,
        _ => return None,
    };
    let model = d.dom.get_by_ref(hum)?.parent();
    if model.is_none() || !d.exists(model) {
        return None;
    }
    let part = d
        .find_named(model, "Torso")
        .or_else(|| d.find_named(model, "UpperTorso"))
        .or_else(|| d.find_named(model, "HumanoidRootPart"))?;
    xform_of(d, part).map(|x| x.pos)
}

/// Draws a 3D-shaded glossy sphere handle (matching Roblox's Resize handle orbs).
fn draw_shaded_sphere(painter: &egui::Painter, center: Pos2, px: f32, rgb: [f32; 3], alpha: f32) {
    if px < 1.0 {
        return;
    }
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let dark = Color32::from_rgba_unmultiplied(
        (rgb[0] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 0.55 * 255.0).clamp(0.0, 255.0) as u8,
        a,
    );
    let mid = Color32::from_rgba_unmultiplied(
        (rgb[0] * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 255.0).clamp(0.0, 255.0) as u8,
        a,
    );
    let hi = Color32::from_rgba_unmultiplied(
        ((rgb[0] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[1] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[2] * 0.55 + 0.45) * 255.0).clamp(0.0, 255.0) as u8,
        ((alpha * 0.85).clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let spec = Color32::from_rgba_unmultiplied(255, 255, 255, ((alpha * 0.55).clamp(0.0, 1.0) * 255.0).round() as u8);
    painter.circle_filled(center, px, dark);
    painter.circle_filled(center - egui::vec2(px * 0.08, px * 0.08), px * 0.88, mid);
    if px >= 4.0 {
        painter.circle_filled(center - egui::vec2(px * 0.22, px * 0.22), px * 0.52, hi);
        painter.circle_filled(center - egui::vec2(px * 0.30, px * 0.32), px * 0.22, spec);
    }
}

/// Draws a 3D beam/lasso between two world points (SelectionPartLasso / SelectionPointLasso / FloorWire).
fn draw_lasso_beam(
    vp: glam::Mat4,
    cam: &Camera,
    rect: Rect,
    from: Vec3,
    to: Vec3,
    world_radius: f32,
    rgb: [f32; 3],
    alpha: f32,
    painter: &egui::Painter,
) {
    let Some(seg) = clip_project_segment(vp, rect, from, to) else {
        return;
    };
    let mid = (from + to) * 0.5;
    let wpp = cam.world_per_px(rect, mid).max(1e-4);
    let px = (world_radius * 2.0 / wpp).clamp(2.5, 10.0);
    let outer = Color32::from_rgba_unmultiplied(
        (rgb[0] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[1] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (rgb[2] * 0.65 * 255.0).clamp(0.0, 255.0) as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let core = Color32::from_rgba_unmultiplied(
        ((rgb[0] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[1] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        ((rgb[2] * 0.8 + 0.2) * 255.0).clamp(0.0, 255.0) as u8,
        (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    painter.line_segment(seg, Stroke::new(px, outer));
    painter.line_segment(seg, Stroke::new((px * 0.5).max(1.5), core));
}

fn adornee(d: &Document, a: Ref) -> Option<(Xform, Vec3)> {
    let ad = match d.prop(a, "Adornee") {
        Some(Variant::Ref(r)) if d.exists(r) => r,
        _ => return None,
    };
    let class = d.class_of(ad)?;
    if class == "Terrain" {
        let xf = xform_of(d, ad).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        return Some((xf, Vec3::ZERO));
    }
    if doc::is_a(&class, "BasePart") {
        return Some((xform_of(d, ad)?, vec3_of(d.prop(ad, "Size")).unwrap_or(Vec3::ONE)));
    }
    if doc::is_a(&class, "Attachment") {
        let xf = rustudio_core::attachment::world(d, ad, true).unwrap_or(Xform {
            pos: Vec3::ZERO,
            rot: Mat3::IDENTITY,
        });
        return Some((xf, Vec3::ZERO));
    }
    if class == "Model" {
        // Its parts' box, axis-aligned to the world.
        let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for r in d.subtree(ad) {
            if d.class_of(r).is_some_and(|c| doc::is_a(&c, "BasePart")) {
                if let (Some(x), Some(s)) = (xform_of(d, r), vec3_of(d.prop(r, "Size"))) {
                    let e = x.rot.x_axis.abs() * s.x * 0.5 + x.rot.y_axis.abs() * s.y * 0.5 + x.rot.z_axis.abs() * s.z * 0.5;
                    lo = lo.min(x.pos - e);
                    hi = hi.max(x.pos + e);
                }
            }
        }
        if lo.x <= hi.x {
            return Some((Xform { pos: (lo + hi) * 0.5, rot: Mat3::IDENTITY }, hi - lo));
        }
    }
    None
}

fn then(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.apply(b.pos), rot: a.rot * b.rot }
}

const ADORN_NEAR_W: f32 = 0.05;

#[inline]
fn clip_to_screen(c: glam::Vec4, rect: Rect) -> Pos2 {
    let ndc = c.truncate() / c.w;
    Pos2::new(
        rect.min.x + (ndc.x + 1.0) * 0.5 * rect.width(),
        rect.min.y + (1.0 - ndc.y) * 0.5 * rect.height(),
    )
}

fn clip_project_segment(vp: glam::Mat4, rect: Rect, a: Vec3, b: Vec3) -> Option<[Pos2; 2]> {
    let mut ca = vp * a.extend(1.0);
    let mut cb = vp * b.extend(1.0);
    if ca.w < ADORN_NEAR_W && cb.w < ADORN_NEAR_W {
        return None;
    }
    if ca.w < ADORN_NEAR_W {
        let t = (ADORN_NEAR_W - ca.w) / (cb.w - ca.w);
        ca = ca + (cb - ca) * t;
    } else if cb.w < ADORN_NEAR_W {
        let t = (ADORN_NEAR_W - cb.w) / (ca.w - cb.w);
        cb = cb + (ca - cb) * t;
    }
    Some([clip_to_screen(ca, rect), clip_to_screen(cb, rect)])
}

/// Sutherland-Hodgman clips a 3D convex polygon against the camera near plane
/// (`clip.w >= ADORN_NEAR_W`) and projects it to screen space with consistent winding.
fn clip_project_poly(vp: glam::Mat4, rect: Rect, pts: &[Vec3]) -> Option<Vec<Pos2>> {
    if pts.len() < 3 {
        return None;
    }
    let clip: Vec<glam::Vec4> = pts.iter().map(|p| vp * p.extend(1.0)).collect();
    let mut out: Vec<glam::Vec4> = Vec::with_capacity(clip.len() + 2);
    let n = clip.len();
    for i in 0..n {
        let a = clip[i];
        let b = clip[(i + 1) % n];
        let a_in = a.w >= ADORN_NEAR_W;
        let b_in = b.w >= ADORN_NEAR_W;
        if a_in {
            out.push(a);
            if !b_in {
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                out.push(a + (b - a) * t);
            }
        } else if b_in {
            let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
            out.push(a + (b - a) * t);
        }
    }
    if out.len() < 3 {
        return None;
    }
    let mut screen: Vec<Pos2> = out.into_iter().map(|c| clip_to_screen(c, rect)).collect();
    let area: f32 = (0..screen.len())
        .map(|i| {
            let (a, b) = (screen[i], screen[(i + 1) % screen.len()]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    if area < 0.0 {
        screen.reverse();
    }
    Some(screen)
}

/// Clips a 3D polyline (or closed loop) against the camera near plane and
/// projects each visible run to 2D screen space. Returns `(runs, closed_loop)`.
fn clip_project_polyline(vp: glam::Mat4, rect: Rect, pts: &[Vec3], closed: bool) -> (Vec<Vec<Pos2>>, bool) {
    if pts.len() < 2 {
        return (Vec::new(), false);
    }
    let clip: Vec<glam::Vec4> = pts.iter().map(|p| vp * p.extend(1.0)).collect();
    if closed && clip.iter().all(|c| c.w >= ADORN_NEAR_W) {
        let screen: Vec<Pos2> = clip.into_iter().map(|c| clip_to_screen(c, rect)).collect();
        return (vec![screen], true);
    }
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };
    let mut runs: Vec<Vec<Pos2>> = Vec::new();
    let mut run: Vec<Pos2> = Vec::new();
    for i in 0..seg_count {
        let a = clip[i];
        let b = clip[(i + 1) % pts.len()];
        let a_in = a.w >= ADORN_NEAR_W;
        let b_in = b.w >= ADORN_NEAR_W;
        match (a_in, b_in) {
            (true, true) => {
                if run.is_empty() {
                    run.push(clip_to_screen(a, rect));
                }
                run.push(clip_to_screen(b, rect));
            }
            (true, false) => {
                if run.is_empty() {
                    run.push(clip_to_screen(a, rect));
                }
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                run.push(clip_to_screen(a + (b - a) * t, rect));
                if run.len() >= 2 {
                    runs.push(std::mem::take(&mut run));
                } else {
                    run.clear();
                }
            }
            (false, true) => {
                let t = (ADORN_NEAR_W - a.w) / (b.w - a.w);
                run.push(clip_to_screen(a + (b - a) * t, rect));
                run.push(clip_to_screen(b, rect));
            }
            (false, false) => {
                if run.len() >= 2 {
                    runs.push(std::mem::take(&mut run));
                } else {
                    run.clear();
                }
            }
        }
    }
    if run.len() >= 2 {
        runs.push(run);
    }
    (runs, false)
}

/// Draws a 3D polyline (or closed loop) with exact camera near-plane clipping
/// and single-stroke rendering so translucent rings have uniform alpha with no
/// vertex overlap dots or behind-camera chord glitches.
fn draw_clipped_polyline(
    vp: glam::Mat4,
    rect: Rect,
    pts: &[Vec3],
    closed: bool,
    stroke: Stroke,
    painter: &egui::Painter,
) {
    let (runs, is_closed) = clip_project_polyline(vp, rect, pts, closed);
    for run in runs {
        if is_closed {
            painter.add(Shape::closed_line(run, stroke));
        } else {
            painter.add(Shape::line(run, stroke));
        }
    }
}

/// Paints camera-facing 3D polygons sorted far-to-near with near-plane clipping.
/// Uses an indexed `egui::Mesh` rather than `Shape::convex_polygon` so acute
/// cone/pyramid tip triangles never trigger egui's AA feather miter spikes.
fn draw_culled_faces(
    vp: glam::Mat4,
    cam_pos: Vec3,
    rect: Rect,
    faces: Vec<Vec<Vec3>>,
    col: Color32,
    painter: &egui::Painter,
    bounds: &mut Option<Rect>,
) {
    let mut visible: Vec<(f32, Vec<Vec3>)> = faces
        .into_iter()
        .filter_map(|poly| {
            if poly.len() < 3 {
                return None;
            }
            let n = (poly[1] - poly[0]).cross(poly[2] - poly[0]);
            if n.dot(cam_pos - poly[0]) <= 0.0 {
                return None;
            }
            let center: Vec3 = poly.iter().copied().sum::<Vec3>() / poly.len() as f32;
            Some(((center - cam_pos).length_squared(), poly))
        })
        .collect();
    visible.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut mesh = egui::Mesh::default();
    for (_, poly) in visible {
        if let Some(screen) = clip_project_poly(vp, rect, &poly) {
            if screen.len() < 3 {
                continue;
            }
            let base = mesh.vertices.len() as u32;
            for p in &screen {
                extend_rect(bounds, *p);
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: *p,
                    uv: egui::epaint::WHITE_UV,
                    color: col,
                });
            }
            for i in 1..(screen.len() as u32 - 1) {
                mesh.indices.push(base);
                mesh.indices.push(base + i);
                mesh.indices.push(base + i + 1);
            }
        }
    }
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
}

#[inline]
fn extend_rect(bounds: &mut Option<Rect>, p: Pos2) {
    match bounds {
        Some(r) => r.extend_with(p),
        None => *bounds = Some(Rect::from_min_max(p, p)),
    }
}

#[inline]
fn extend_rect_with(bounds: &mut Option<Rect>, add: Rect) {
    match bounds {
        Some(r) => *r = r.union(add),
        None => *bounds = Some(add),
    }
}

impl Gui {
    /// Synchronous screen-space hit test against exact per-handle 2D segments,
    /// rings, cones, and grab spheres drawn this frame for visible `Handles`
    /// and `ArcHandles` instances.
    ///
    /// Uses touch-friendly screen-space slop (`28.0` dp on touch, `12.0` dp on
    /// mouse) and avoids false hits in the empty space between rotation rings.
    pub fn hit_test_handle_adorn(&self, pos: Pos2, touch: bool) -> bool {
        let p = self.pointer_map.map_or(pos, |m| m * pos);
        let slop = if touch {
            HANDLE_HIT_SLOP_TOUCH
        } else {
            HANDLE_HIT_SLOP_MOUSE
        };
        let key = self as *const Self as usize;
        let map = handle_hits_map().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).is_some_and(|hits| hits.hit_test(p, slop))
    }

    /// Collects depth-tested (`AlwaysOnTop == false`) 3D adornments for GPU `AdornPass`,
    /// so walls and parts occlude them against the scene depth buffer.
    pub fn collect_depth_tested_adornments(&mut self, d: &Document) -> Vec<rustudio_render::adorn::AdornDraw> {
        use rustudio_render::adorn::{AdornDraw, AdornShape};
        self.depth_tested_adorn_gpu = true;
        let mut out = Vec::new();
        let mut list: Vec<Ref> = self.adorn_roots.iter().copied().filter(|r| d.exists(*r)).collect();
        if !self.adorn_pg.is_empty() {
            if self.adorn_pg_order.is_none() {
                self.adorn_pg_order = Some(match self.adorn_pg_of {
                    Some(pg) => d.subtree(pg).into_iter().filter(|r| self.adorn_pg.contains(r)).collect(),
                    None => Vec::new(),
                });
            }
            list.extend(self.adorn_pg_order.iter().flatten().copied().filter(|r| d.exists(*r)));
        }
        // AdornPass cylinder/cone align along local +X; Roblox Cylinder/Cone align along local Z/-Z.
        let z_to_x = Mat3::from_cols(Vec3::Z, Vec3::Y, -Vec3::X);
        let neg_z_to_x = Mat3::from_cols(-Vec3::Z, Vec3::Y, Vec3::X);
        for a in list {
            let Some(class) = d.class_of(a) else { continue };
            if !boolp(d, a, "Visible", true) {
                continue;
            }
            let alpha = (1.0 - num(d, a, "Transparency", 0.0)).clamp(0.0, 1.0);
            if alpha <= 0.001 {
                continue;
            }
            let Some((cf, size)) = adornee(d, a) else { continue };
            let rgb = adorn_rgb(d, a, "Color3", "Color", [13.0 / 255.0, 105.0 / 255.0, 172.0 / 255.0]);
            let color = [rgb[0], rgb[1], rgb[2], alpha];
            match class.as_str() {
                "SelectionBox" => {
                    let h = size * 0.5 + Vec3::splat(0.02);
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                        out.push(AdornDraw {
                            xf: cf,
                            scale: h * 2.0,
                            shape: AdornShape::Box,
                            color: [srgb[0], srgb[1], srgb[2], (1.0 - surf_t) * alpha],
                            always_on_top: false,
                        });
                    }
                    let lt = num(d, a, "LineThickness", 0.15).max(0.02);
                    // 12 edges as thin depth-tested boxes
                    for (axis, len, u, v) in [
                        (0, h.x * 2.0 + lt, h.y, h.z),
                        (1, h.y * 2.0 + lt, h.x, h.z),
                        (2, h.z * 2.0 + lt, h.x, h.y),
                    ] {
                        for su in [-1.0_f32, 1.0] {
                            for sv in [-1.0_f32, 1.0] {
                                let (off, sc) = match axis {
                                    0 => (Vec3::new(0.0, su * u, sv * v), Vec3::new(len, lt, lt)),
                                    1 => (Vec3::new(su * u, 0.0, sv * v), Vec3::new(lt, len, lt)),
                                    _ => (Vec3::new(su * u, sv * v, 0.0), Vec3::new(lt, lt, len)),
                                };
                                out.push(AdornDraw {
                                    xf: Xform { pos: cf.apply(off), rot: cf.rot },
                                    scale: sc,
                                    shape: AdornShape::Box,
                                    color,
                                    always_on_top: false,
                                });
                            }
                        }
                    }
                }
                "SelectionSphere" => {
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        let rad = (size * 0.5).length().max(0.5);
                        let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                        out.push(AdornDraw {
                            xf: cf,
                            scale: Vec3::splat(rad),
                            shape: AdornShape::Sphere,
                            color: [srgb[0], srgb[1], srgb[2], (1.0 - surf_t) * alpha],
                            always_on_top: false,
                        });
                    }
                }
                "BoxHandleAdornment"
                | "SphereHandleAdornment"
                | "CylinderHandleAdornment"
                | "ConeHandleAdornment"
                | "PyramidHandleAdornment"
                | "LineHandleAdornment" => {
                    if boolp(d, a, "AlwaysOnTop", false) {
                        continue;
                    }
                    let local = match d.prop(a, "CFrame") {
                        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
                        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                    };
                    let rel = vec3_of(d.prop(a, "SizeRelativeOffset")).unwrap_or(Vec3::ZERO);
                    let base = then(&Xform { pos: cf.apply(size * rel * 0.5), rot: cf.rot }, &local);
                    match class.as_str() {
                        "BoxHandleAdornment" => {
                            let s = vec3_of(d.prop(a, "Size")).unwrap_or(Vec3::ONE);
                            if s.x > 1e-5 && s.y > 1e-5 && s.z > 1e-5 {
                                out.push(AdornDraw { xf: base, scale: s, shape: AdornShape::Box, color, always_on_top: false });
                            }
                        }
                        "SphereHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            if r > 1e-5 {
                                out.push(AdornDraw { xf: base, scale: Vec3::splat(r), shape: AdornShape::Sphere, color, always_on_top: false });
                            }
                        }
                        "CylinderHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            let inner = num(d, a, "InnerRadius", 0.0).clamp(0.0, r);
                            let angle_deg = num(d, a, "Angle", 360.0).clamp(0.0, 360.0);
                            if r > 1e-5 && h > 1e-5 && inner <= 1e-4 && angle_deg >= 359.9 {
                                out.push(AdornDraw {
                                    xf: Xform { pos: base.pos, rot: base.rot * z_to_x },
                                    scale: Vec3::new(h * 0.5, r, r),
                                    shape: AdornShape::Cylinder,
                                    color,
                                    always_on_top: false,
                                });
                            }
                        }
                        "ConeHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            if r > 1e-5 && h > 1e-5 {
                                out.push(AdornDraw {
                                    xf: Xform { pos: base.pos, rot: base.rot * neg_z_to_x },
                                    scale: Vec3::new(h, r, r),
                                    shape: AdornShape::Cone,
                                    color,
                                    always_on_top: false,
                                });
                            }
                        }
                        "PyramidHandleAdornment" => {
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            let s = num(d, a, "Size", 1.0).max(0.0);
                            let sides = (num(d, a, "Sides", 4.0).round() as i32).clamp(3, 32);
                            if s > 1e-5 && h > 1e-5 && sides == 4 {
                                out.push(AdornDraw {
                                    xf: base,
                                    scale: Vec3::new(s, s, h),
                                    shape: AdornShape::Pyramid,
                                    color,
                                    always_on_top: false,
                                });
                            }
                        }
                        "LineHandleAdornment" => {
                            let l = num(d, a, "Length", 5.0).max(0.0);
                            let r = (num(d, a, "Thickness", 1.0).max(1.0) * 0.015).clamp(0.015, 0.25);
                            if l > 1e-5 {
                                out.push(AdornDraw {
                                    xf: Xform {
                                        pos: base.apply(Vec3::new(0.0, 0.0, -l * 0.5)),
                                        rot: base.rot * neg_z_to_x,
                                    },
                                    scale: Vec3::new(l * 0.5, r, r),
                                    shape: AdornShape::Cylinder,
                                    color,
                                    always_on_top: false,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Adornments the scripts made, under the LocalPlayer's PlayerGui and in
    /// Workspace (found with `sync_roots`' scan: `adorn_roots`).
    pub(super) fn draw_adornments(
        &mut self,
        d: &Document,
        cam: &Camera,
        rect: Rect,
        painter: &egui::Painter,
        mut tex_ctx: Option<(&egui::Context, &mut AssetStore)>,
    ) {
        self.adorn_screen_rects.clear();
        let mut handle_hits = HandleAdornHits::default();
        let mut list: Vec<Ref> = self.adorn_roots.iter().copied().filter(|r| d.exists(*r)).collect();
        // The LocalPlayer's PlayerGui's, in tree order (`sync_roots` keeps
        // the set from the journal; the order is found again when it changes).
        if !self.adorn_pg.is_empty() {
            if self.adorn_pg_order.is_none() {
                self.adorn_pg_order = Some(match self.adorn_pg_of {
                    Some(pg) => d.subtree(pg).into_iter().filter(|r| self.adorn_pg.contains(r)).collect(),
                    None => Vec::new(),
                });
            }
            list.extend(self.adorn_pg_order.iter().flatten().copied().filter(|r| d.exists(*r)));
        }
        let vp = cam.view_proj(rect);
        let proj = |p: Vec3| cam.project(rect, p);
        for a in list {
            let Some(class) = d.class_of(a) else { continue };
            if !boolp(d, a, "Visible", true) {
                continue;
            }
            let alpha = (1.0 - num(d, a, "Transparency", 0.0)).clamp(0.0, 1.0);
            if alpha <= 0.001 {
                continue;
            }
            let rgb = adorn_rgb(d, a, "Color3", "Color", [13.0 / 255.0, 105.0 / 255.0, 172.0 / 255.0]);
            let col = rgba(rgb, alpha);

            // Non-Adornee 3D adornments: SelectionPartLasso, SelectionPointLasso, FloorWire.
            match class.as_str() {
                "SelectionPartLasso" => {
                    if let (Some(from), Some(Variant::Ref(part))) = (humanoid_origin(d, a), d.prop(a, "Part")) {
                        if d.exists(part) {
                            if let Some(xf) = xform_of(d, part) {
                                draw_lasso_beam(vp, cam, rect, from, xf.pos, 0.14, rgb, alpha, painter);
                            }
                        }
                    }
                    continue;
                }
                "SelectionPointLasso" => {
                    if let (Some(from), Some(to)) = (humanoid_origin(d, a), vec3_of(d.prop(a, "Point"))) {
                        draw_lasso_beam(vp, cam, rect, from, to, 0.14, rgb, alpha, painter);
                    }
                    continue;
                }
                "FloorWire" => {
                    let end = |k: &str| match d.prop(a, k) {
                        Some(Variant::Ref(r)) if d.exists(r) => xform_of(d, r).map(|x| x.pos),
                        _ => None,
                    };
                    if let (Some(from), Some(to)) = (end("From"), end("To")) {
                        let wr = num(d, a, "WireRadius", 0.0625).max(0.03);
                        draw_lasso_beam(vp, cam, rect, from, to, wr, rgb, alpha, painter);
                    }
                    continue;
                }
                _ => {}
            }

            let Some((cf, size)) = adornee(d, a) else { continue };
            let mut hit_bounds: Option<Rect> = None;
            let sphere = |c: Vec3, r: f32, colour: Color32, hit: &mut Option<Rect>| {
                if let Some(p) = proj(c) {
                    let px = r / cam.world_per_px(rect, c);
                    painter.circle_filled(p, px, colour);
                    extend_rect_with(hit, Rect::from_center_size(p, egui::Vec2::splat((px * 2.0).max(4.0))));
                }
            };
            match class.as_str() {
                "SelectionBox" => {
                    if self.depth_tested_adorn_gpu {
                        continue;
                    }
                    let h = size * 0.5 + Vec3::splat(0.02);
                    let pt = |x: f32, y: f32, z: f32| cf.apply(Vec3::new(x * h.x, y * h.y, z * h.z));
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                        let scol = rgba(srgb, (1.0 - surf_t) * alpha);
                        let faces = vec![
                            vec![pt(1., -1., -1.), pt(1., 1., -1.), pt(1., 1., 1.), pt(1., -1., 1.)],
                            vec![pt(-1., -1., -1.), pt(-1., -1., 1.), pt(-1., 1., 1.), pt(-1., 1., -1.)],
                            vec![pt(-1., 1., -1.), pt(-1., 1., 1.), pt(1., 1., 1.), pt(1., 1., -1.)],
                            vec![pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., -1., 1.), pt(-1., -1., 1.)],
                            vec![pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.)],
                            vec![pt(-1., -1., -1.), pt(-1., 1., -1.), pt(1., 1., -1.), pt(1., -1., -1.)],
                        ];
                        draw_culled_faces(vp, cam.pos, rect, faces, scol, painter, &mut None);
                    }
                    let lt = num(d, a, "LineThickness", 0.15).max(0.02);
                    let wpp = cam.world_per_px(rect, cf.pos).max(1e-4);
                    let stroke = Stroke::new((lt / wpp).clamp(1.75, 8.0), col);
                    let corners = [
                        pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., 1., -1.), pt(-1., 1., -1.),
                        pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.),
                    ];
                    const EDGES: [(usize, usize); 12] = [
                        (0, 1), (1, 2), (2, 3), (3, 0),
                        (4, 5), (5, 6), (6, 7), (7, 4),
                        (0, 4), (1, 5), (2, 6), (3, 7),
                    ];
                    for (i, j) in EDGES {
                        if let Some(seg) = clip_project_segment(vp, rect, corners[i], corners[j]) {
                            painter.line_segment(seg, stroke);
                        }
                    }
                }
                "SelectionSphere" => {
                    let rad = (size * 0.5).length().max(0.5);
                    let surf_t = num(d, a, "SurfaceTransparency", 1.0).clamp(0.0, 1.0);
                    if surf_t < 0.999 {
                        if let Some(p) = proj(cf.pos) {
                            let px = rad / cam.world_per_px(rect, cf.pos).max(1e-4);
                            let srgb = adorn_rgb(d, a, "SurfaceColor3", "SurfaceColor", rgb);
                            painter.circle_filled(p, px, rgba(srgb, (1.0 - surf_t) * alpha));
                        }
                    }
                    let stroke = Stroke::new(2.0, col);
                    for (u, v) in [(Vec3::X, Vec3::Y), (Vec3::X, Vec3::Z), (Vec3::Y, Vec3::Z)] {
                        let pts: Vec<Vec3> = (0..48)
                            .map(|i| {
                                let t = i as f32 / 48.0 * std::f32::consts::TAU;
                                cf.apply((u * t.cos() + v * t.sin()) * rad)
                            })
                            .collect();
                        draw_clipped_polyline(vp, rect, &pts, true, stroke, painter);
                    }
                }
                "SurfaceSelection" => {
                    let face = rustudio_render::scene::enum_u32(d.prop(a, "TargetSurface")).unwrap_or(0);
                    let h = size * 0.5 + Vec3::splat(0.02);
                    let pt = |x: f32, y: f32, z: f32| cf.apply(Vec3::new(x * h.x, y * h.y, z * h.z));
                    let quad = match face {
                        0 => vec![pt(1., -1., -1.), pt(1., 1., -1.), pt(1., 1., 1.), pt(1., -1., 1.)],   // Right
                        1 => vec![pt(-1., 1., -1.), pt(-1., 1., 1.), pt(1., 1., 1.), pt(1., 1., -1.)],   // Top
                        2 => vec![pt(-1., -1., 1.), pt(1., -1., 1.), pt(1., 1., 1.), pt(-1., 1., 1.)],   // Back
                        3 => vec![pt(-1., -1., -1.), pt(-1., -1., 1.), pt(-1., 1., 1.), pt(-1., 1., -1.)], // Left
                        4 => vec![pt(-1., -1., -1.), pt(1., -1., -1.), pt(1., -1., 1.), pt(-1., -1., 1.)], // Bottom
                        _ => vec![pt(-1., -1., -1.), pt(-1., 1., -1.), pt(1., 1., -1.), pt(1., -1., -1.)], // Front
                    };
                    if let Some(screen) = clip_project_poly(vp, rect, &quad) {
                        painter.add(Shape::convex_polygon(screen, rgba(rgb, alpha * 0.25), Stroke::NONE));
                    }
                    draw_clipped_polyline(vp, rect, &quad, true, Stroke::new(2.5, col), painter);
                }
                "Handles" => {
                    let faces = match d.prop(a, "Faces") {
                        Some(Variant::Faces(f)) => f,
                        _ => rbx_dom_weak::types::Faces::all(),
                    };
                    // Enum.HandlesStyle: Resize = 0 (spheres), Movement = 1 (arrows/cones)
                    let style = rustudio_render::scene::enum_u32(d.prop(a, "Style")).unwrap_or(0);
                    use rbx_dom_weak::types::Faces as F;
                    let mut items: Vec<(f32, Vec3, Vec3, Vec3)> = Vec::with_capacity(6);
                    for (flag, n) in [
                        (F::RIGHT, Vec3::X),
                        (F::LEFT, -Vec3::X),
                        (F::TOP, Vec3::Y),
                        (F::BOTTOM, -Vec3::Y),
                        (F::BACK, Vec3::Z),
                        (F::FRONT, -Vec3::Z),
                    ] {
                        if faces.contains(flag) {
                            let half = (n * size).abs().max_element() * 0.5;
                            let world_base = cf.apply(n * half);
                            let world_pos = cf.apply(n * (half + 2.0));
                            let world_dir = (cf.rot * n).normalize_or_zero();
                            items.push(((world_pos - cam.pos).length_squared(), world_base, world_pos, world_dir));
                        }
                    }
                    items.sort_by(|a, b| b.0.total_cmp(&a.0));
                    for (_, world_base, world_pos, world_dir) in items {
                        if style == 1 {
                            // Movement arrow: shaft from face + cone head
                            let tip = world_pos + world_dir * 0.85;
                            let base_cone = world_pos - world_dir * 0.35;
                            let wpp = cam.world_per_px(rect, world_pos).max(1e-4);
                            let shaft_px = (0.18 / wpp).clamp(2.0, 6.0);
                            if let Some(seg) = clip_project_segment(vp, rect, world_base, base_cone) {
                                painter.line_segment(seg, Stroke::new(shaft_px, col));
                                if alpha > 0.01 && seg_intersects_rect(seg[0], seg[1], rect) {
                                    handle_hits.segments.push((seg[0], seg[1], shaft_px * 0.5));
                                }
                            }
                            if alpha > 0.01 {
                                if let Some(cone_seg) = clip_project_segment(vp, rect, base_cone, tip) {
                                    if seg_intersects_rect(cone_seg[0], cone_seg[1], rect) {
                                        let cone_half = (0.45 / wpp).clamp(2.0, 14.0);
                                        handle_hits.segments.push((cone_seg[0], cone_seg[1], cone_half));
                                    }
                                }
                                if let Some(tp) = proj(tip) {
                                    let tip_r = (0.35 / wpp).clamp(2.0, 10.0);
                                    if Rect::from_center_size(tp, egui::Vec2::splat(tip_r * 2.0)).intersects(rect) {
                                        handle_hits.discs.push((tp, tip_r));
                                    }
                                }
                            }
                            let up = if world_dir.y.abs() < 0.7 { Vec3::Y } else { Vec3::X };
                            let u = world_dir.cross(up).normalize_or_zero();
                            let v = world_dir.cross(u).normalize_or_zero();
                            let segs = 12usize;
                            let cr = 0.45;
                            let mut cfaces = Vec::with_capacity(segs + 1);
                            let mut cap = Vec::with_capacity(segs);
                            for i in 0..segs {
                                let t0 = i as f32 / segs as f32 * std::f32::consts::TAU;
                                let t1 = ((i + 1) % segs) as f32 / segs as f32 * std::f32::consts::TAU;
                                let p0 = base_cone + (u * t0.cos() + v * t0.sin()) * cr;
                                let p1 = base_cone + (u * t1.cos() + v * t1.sin()) * cr;
                                cfaces.push(vec![p0, p1, tip]);
                                cap.push(p0);
                            }
                            cap.reverse();
                            cfaces.push(cap);
                            let mut cone_bounds: Option<Rect> = None;
                            draw_culled_faces(vp, cam.pos, rect, cfaces, col, painter, &mut cone_bounds);
                            if alpha > 0.01 {
                                if let Some(cb) = cone_bounds {
                                    if cb.intersects(rect) {
                                        handle_hits.rects.push(cb);
                                    }
                                }
                            }
                        } else if let Some(p) = proj(world_pos) {
                            let px = HANDLE_R / cam.world_per_px(rect, world_pos).max(1e-4);
                            draw_shaded_sphere(painter, p, px, rgb, alpha);
                            if alpha > 0.01 {
                                let hit_r = px.max(2.0);
                                if Rect::from_center_size(p, egui::Vec2::splat(hit_r * 2.0)).intersects(rect) {
                                    handle_hits.discs.push((p, hit_r));
                                }
                            }
                        }
                    }
                }
                "ArcHandles" => {
                    let radius = (size * 0.5).length() + 2.0;
                    let axes = match d.prop(a, "Axes") {
                        Some(Variant::Axes(x)) => x,
                        _ => rbx_dom_weak::types::Axes::all(),
                    };
                    use rbx_dom_weak::types::Axes as A;
                    for (flag, u, v, arc_rgb) in [
                        (A::X, Vec3::Y, Vec3::Z, [220.0 / 255.0, 30.0 / 255.0, 30.0 / 255.0]),
                        (A::Y, Vec3::X, Vec3::Z, [40.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0]),
                        (A::Z, Vec3::X, Vec3::Y, [40.0 / 255.0, 40.0 / 255.0, 230.0 / 255.0]),
                    ] {
                        if !axes.contains(flag) {
                            continue;
                        }
                        let c = rgba(arc_rgb, alpha);
                        let pts: Vec<Vec3> = (0..64)
                            .map(|i| {
                                let t = i as f32 / 64.0 * std::f32::consts::TAU;
                                cf.apply((u * t.cos() + v * t.sin()) * radius)
                            })
                            .collect();
                        let stroke = Stroke::new(1.75, c);
                        let (runs, is_closed) = clip_project_polyline(vp, rect, &pts, true);
                        let ring_half_w = stroke.width * 0.5;
                        for run in runs {
                            if alpha > 0.01 && run.len() >= 2 {
                                for win in run.windows(2) {
                                    if seg_intersects_rect(win[0], win[1], rect) {
                                        handle_hits.segments.push((win[0], win[1], ring_half_w));
                                    }
                                }
                                if is_closed {
                                    let a_pt = *run.last().unwrap();
                                    let b_pt = run[0];
                                    if seg_intersects_rect(a_pt, b_pt, rect) {
                                        handle_hits.segments.push((a_pt, b_pt, ring_half_w));
                                    }
                                }
                            }
                            if is_closed {
                                painter.add(Shape::closed_line(run, stroke));
                            } else {
                                painter.add(Shape::line(run, stroke));
                            }
                        }
                        let spot = if flag == A::X { Vec3::Z } else if flag == A::Y { Vec3::X } else { Vec3::Y };
                        for sign in [1.0_f32, -1.0] {
                            let wp = cf.apply(spot * (radius * sign));
                            if let Some(p) = proj(wp) {
                                let px = HANDLE_R / cam.world_per_px(rect, wp).max(1e-4);
                                draw_shaded_sphere(painter, p, px, arc_rgb, alpha);
                                if alpha > 0.01 {
                                    let hit_r = px.max(2.0);
                                    if Rect::from_center_size(p, egui::Vec2::splat(hit_r * 2.0)).intersects(rect) {
                                        handle_hits.discs.push((p, hit_r));
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {
                    let local = match d.prop(a, "CFrame") {
                        Some(Variant::CFrame(c)) => Xform::from_cframe(&c),
                        _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                    };
                    let rel = vec3_of(d.prop(a, "SizeRelativeOffset")).unwrap_or(Vec3::ZERO);
                    let base = then(&Xform { pos: cf.apply(size * rel * 0.5), rot: cf.rot }, &local);
                    let boxed = |s: Vec3, off: Vec3, hit: &mut Option<Rect>| {
                        let h = s * 0.5;
                        let c = |x: f32, y: f32, z: f32| base.apply(off + Vec3::new(x * h.x, y * h.y, z * h.z));
                        let faces = vec![
                            vec![c(1., -1., -1.), c(1., 1., -1.), c(1., 1., 1.), c(1., -1., 1.)],
                            vec![c(-1., -1., -1.), c(-1., -1., 1.), c(-1., 1., 1.), c(-1., 1., -1.)],
                            vec![c(-1., 1., -1.), c(-1., 1., 1.), c(1., 1., 1.), c(1., 1., -1.)],
                            vec![c(-1., -1., -1.), c(1., -1., -1.), c(1., -1., 1.), c(-1., -1., 1.)],
                            vec![c(-1., -1., 1.), c(1., -1., 1.), c(1., 1., 1.), c(-1., 1., 1.)],
                            vec![c(-1., -1., -1.), c(-1., 1., -1.), c(1., 1., -1.), c(1., -1., -1.)],
                        ];
                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, hit);
                    };
                    let always_on_top = boolp(d, a, "AlwaysOnTop", false);
                    let skip_2d = self.depth_tested_adorn_gpu && !always_on_top;
                    match class.as_str() {
                        "SphereHandleAdornment" => {
                            let rad = num(d, a, "Radius", 1.0);
                            if skip_2d {
                                if let Some(p) = proj(base.pos) {
                                    let px = rad / cam.world_per_px(rect, base.pos).max(1e-4);
                                    extend_rect_with(&mut hit_bounds, Rect::from_center_size(p, egui::Vec2::splat((px * 2.0).max(4.0))));
                                }
                            } else {
                                sphere(base.pos, rad, col, &mut hit_bounds);
                            }
                        }
                        "BoxHandleAdornment" => {
                            let s = vec3_of(d.prop(a, "Size")).unwrap_or(Vec3::ONE);
                            if skip_2d {
                                let h = s * 0.5;
                                for sx in [-1.0_f32, 1.0] {
                                    for sy in [-1.0_f32, 1.0] {
                                        for sz in [-1.0_f32, 1.0] {
                                            if let Some(p) = proj(base.apply(Vec3::new(sx * h.x, sy * h.y, sz * h.z))) {
                                                extend_rect(&mut hit_bounds, p);
                                            }
                                        }
                                    }
                                }
                            } else {
                                boxed(s, Vec3::ZERO, &mut hit_bounds);
                            }
                        }
                        "ImageHandleAdornment" => {
                            let (w, h) = match d.prop(a, "Size") {
                                Some(Variant::Vector2(v)) => (v.x, v.y),
                                _ => (1.0, 1.0),
                            };
                            let img_id = match d.prop(a, "Image") {
                                Some(Variant::Content(c)) => c.as_uri().map(|s| s.to_string()),
                                Some(Variant::ContentId(c)) => Some(c.as_str().to_string()),
                                Some(Variant::String(s)) => Some(s.clone()),
                                _ => None,
                            }
                            .filter(|s| !s.is_empty());
                            let tid = img_id.as_deref().and_then(|id| {
                                let (ctx, store) = tex_ctx.as_mut()?;
                                self.texture(ctx, store, d.path.as_deref().and_then(|p| p.parent()), id).map(|(tid, _)| tid)
                            });
                            let hw = w * 0.5;
                            let hh = h * 0.5;
                            let corners_w = [
                                base.apply(Vec3::new(-hw, hh, 0.0)),
                                base.apply(Vec3::new(hw, hh, 0.0)),
                                base.apply(Vec3::new(hw, -hh, 0.0)),
                                base.apply(Vec3::new(-hw, -hh, 0.0)),
                            ];
                            let mut drew_tex = false;
                            if let Some(tid) = tid {
                                if let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
                                    proj(corners_w[0]),
                                    proj(corners_w[1]),
                                    proj(corners_w[2]),
                                    proj(corners_w[3]),
                                ) {
                                    let mut mesh = egui::Mesh::with_texture(tid);
                                    let uv_corners = [
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                        egui::pos2(0.0, 1.0),
                                    ];
                                    for (pos, uv) in [p0, p1, p2, p3].into_iter().zip(uv_corners) {
                                        mesh.vertices.push(egui::epaint::Vertex { pos, uv, color: col });
                                        extend_rect(&mut hit_bounds, pos);
                                    }
                                    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
                                    painter.add(Shape::mesh(mesh));
                                    drew_tex = true;
                                }
                            }
                            if !drew_tex {
                                boxed(Vec3::new(w, h, 0.05), Vec3::ZERO, &mut hit_bounds);
                            }
                        }
                        "CylinderHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            let inner = num(d, a, "InnerRadius", 0.0).clamp(0.0, r);
                            let angle_deg = num(d, a, "Angle", 360.0).clamp(0.0, 360.0);
                            if skip_2d && inner <= 1e-4 && angle_deg >= 359.9 {
                                for z in [-h * 0.5, h * 0.5] {
                                    for (x, y) in [(r, 0.0), (-r, 0.0), (0.0, r), (0.0, -r)] {
                                        if let Some(p) = proj(base.apply(Vec3::new(x, y, z))) {
                                            extend_rect(&mut hit_bounds, p);
                                        }
                                    }
                                }
                            } else if r > 1e-5 && angle_deg > 1e-4 {
                                let full = angle_deg >= 359.9;
                                let sweep = angle_deg.to_radians();
                                let wpp = cam.world_per_px(rect, base.pos).max(1e-5);
                                if inner > 1e-4 && inner < r {
                                    // Hollow ring / annulus (e.g. PointLight / SpotLight / RotateDragger rings).
                                    let dr = r - inner;
                                    let mid_r = 0.5 * (r + inner);
                                    let px_thick = dr.max(h) / wpp;
                                    let segs = ((angle_deg / 360.0) * 64.0).ceil().clamp(8.0, 64.0) as usize;
                                    if inner >= r * 0.75 && h <= dr * 4.0 && px_thick <= 4.0 {
                                        let count = if full { segs } else { segs + 1 };
                                        let pts: Vec<Vec3> = (0..count)
                                            .map(|i| {
                                                let t = (i as f32 / segs as f32) * sweep;
                                                base.apply(Vec3::new(t.cos() * mid_r, t.sin() * mid_r, 0.0))
                                            })
                                            .collect();
                                        draw_clipped_polyline(
                                            vp,
                                            rect,
                                            &pts,
                                            full,
                                            Stroke::new(px_thick.clamp(1.25, 4.0), col),
                                            painter,
                                        );
                                        for pt in &pts {
                                            if let Some(sp) = proj(*pt) {
                                                extend_rect(&mut hit_bounds, sp);
                                            }
                                        }
                                    } else {
                                        let z0 = -h * 0.5;
                                        let z1 = h * 0.5;
                                        let ring_pt = |rad: f32, i: usize, z: f32| {
                                            let t = (i as f32 / segs as f32) * sweep;
                                            base.apply(Vec3::new(t.cos() * rad, t.sin() * rad, z))
                                        };
                                        let mut faces = Vec::with_capacity(segs * 4 + 2);
                                        for i in 0..segs {
                                            let j = if full && i + 1 == segs { 0 } else { i + 1 };
                                            let o00 = ring_pt(r, i, z0);
                                            let o10 = ring_pt(r, j, z0);
                                            let o11 = ring_pt(r, j, z1);
                                            let o01 = ring_pt(r, i, z1);
                                            let i00 = ring_pt(inner, i, z0);
                                            let i10 = ring_pt(inner, j, z0);
                                            let i11 = ring_pt(inner, j, z1);
                                            let i01 = ring_pt(inner, i, z1);
                                            if h > 1e-5 {
                                                faces.push(vec![o00, o10, o11, o01]);
                                                faces.push(vec![i10, i00, i01, i11]);
                                            }
                                            faces.push(vec![i01, o01, o11, i11]);
                                            faces.push(vec![o00, i00, i10, o10]);
                                        }
                                        if !full && h > 1e-5 {
                                            faces.push(vec![ring_pt(inner, 0, z0), ring_pt(r, 0, z0), ring_pt(r, 0, z1), ring_pt(inner, 0, z1)]);
                                            faces.push(vec![ring_pt(r, segs, z0), ring_pt(inner, segs, z0), ring_pt(inner, segs, z1), ring_pt(r, segs, z1)]);
                                        }
                                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                    }
                                } else {
                                    // Solid cylinder (e.g. SpotLight / SurfaceLight rays, dragger shafts).
                                    let px_diam = (2.0 * r) / wpp;
                                    let z0 = -h * 0.5;
                                    let z1 = h * 0.5;
                                    if h > r * 4.0 && px_diam <= 3.0 {
                                        if let Some(seg) = clip_project_segment(
                                            vp,
                                            rect,
                                            base.apply(Vec3::new(0.0, 0.0, z0)),
                                            base.apply(Vec3::new(0.0, 0.0, z1)),
                                        ) {
                                            painter.line_segment(seg, Stroke::new(px_diam.clamp(1.25, 3.0), col));
                                            extend_rect(&mut hit_bounds, seg[0]);
                                            extend_rect(&mut hit_bounds, seg[1]);
                                        }
                                    } else {
                                        let segs = ((angle_deg / 360.0) * 32.0).ceil().clamp(6.0, 32.0) as usize;
                                        let ring_pt = |i: usize, z: f32| {
                                            let t = (i as f32 / segs as f32) * sweep;
                                            base.apply(Vec3::new(t.cos() * r, t.sin() * r, z))
                                        };
                                        let mut faces = Vec::with_capacity(segs + 4);
                                        for i in 0..segs {
                                            let j = if full && i + 1 == segs { 0 } else { i + 1 };
                                            if h > 1e-5 {
                                                faces.push(vec![ring_pt(i, z0), ring_pt(j, z0), ring_pt(j, z1), ring_pt(i, z1)]);
                                            }
                                        }
                                        if full {
                                            let top: Vec<Vec3> = (0..segs).map(|i| ring_pt(i, z1)).collect();
                                            let bot: Vec<Vec3> = (0..segs).rev().map(|i| ring_pt(i, z0)).collect();
                                            faces.push(top);
                                            faces.push(bot);
                                        } else {
                                            let c0 = base.apply(Vec3::new(0.0, 0.0, z0));
                                            let c1 = base.apply(Vec3::new(0.0, 0.0, z1));
                                            for i in 0..segs {
                                                faces.push(vec![c1, ring_pt(i, z1), ring_pt(i + 1, z1)]);
                                                faces.push(vec![c0, ring_pt(i + 1, z0), ring_pt(i, z0)]);
                                            }
                                            if h > 1e-5 {
                                                faces.push(vec![c0, ring_pt(0, z0), ring_pt(0, z1), c1]);
                                                faces.push(vec![ring_pt(segs, z0), c0, c1, ring_pt(segs, z1)]);
                                            }
                                        }
                                        draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                    }
                                }
                            }
                        }
                        "ConeHandleAdornment" => {
                            let r = num(d, a, "Radius", 1.0).max(0.0);
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            if r > 1e-5 && h > 1e-5 {
                                let apex = base.apply(Vec3::new(0.0, 0.0, -h));
                                if skip_2d {
                                    for pt in [
                                        apex,
                                        base.apply(Vec3::new(r, 0.0, 0.0)),
                                        base.apply(Vec3::new(-r, 0.0, 0.0)),
                                        base.apply(Vec3::new(0.0, r, 0.0)),
                                        base.apply(Vec3::new(0.0, -r, 0.0)),
                                    ] {
                                        if let Some(p) = proj(pt) {
                                            extend_rect(&mut hit_bounds, p);
                                        }
                                    }
                                } else {
                                    let segs = 24usize;
                                    let ring_pt = |i: usize| {
                                        let t = (i as f32 / segs as f32) * std::f32::consts::TAU;
                                        base.apply(Vec3::new(t.cos() * r, t.sin() * r, 0.0))
                                    };
                                    let mut faces = Vec::with_capacity(segs + 1);
                                    let mut base_cap = Vec::with_capacity(segs);
                                    for i in 0..segs {
                                        let p0 = ring_pt(i);
                                        let p1 = ring_pt((i + 1) % segs);
                                        faces.push(vec![p1, p0, apex]);
                                        base_cap.push(p0);
                                    }
                                    faces.push(base_cap);
                                    draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                }
                            }
                        }
                        "PyramidHandleAdornment" => {
                            let h = num(d, a, "Height", 1.0).max(0.0);
                            let s = num(d, a, "Size", 1.0).max(0.0);
                            let sides = (num(d, a, "Sides", 4.0).round() as i32).clamp(3, 32) as usize;
                            if s > 1e-5 && h > 1e-5 {
                                let n = sides as f32;
                                let c = (std::f32::consts::PI / n).cos();
                                let denom = c + if sides % 2 == 1 { 1.0 } else { c };
                                let rad = (s / denom.max(1e-4)).max(1e-5);
                                let step = std::f32::consts::TAU / n;
                                let start = std::f32::consts::PI / n + std::f32::consts::FRAC_PI_2;
                                let ring: Vec<Vec3> = (0..sides)
                                    .map(|i| {
                                        let ang = i as f32 * step + start;
                                        base.apply(Vec3::new(ang.cos() * rad, ang.sin() * rad, 0.0))
                                    })
                                    .collect();
                                let apex = base.apply(Vec3::new(0.0, 0.0, -h));
                                if skip_2d && sides == 4 {
                                    for pt in ring.iter().copied().chain(std::iter::once(apex)) {
                                        if let Some(p) = proj(pt) {
                                            extend_rect(&mut hit_bounds, p);
                                        }
                                    }
                                } else {
                                    let mut faces = Vec::with_capacity(sides + 1);
                                    for i in 0..sides {
                                        let b0 = ring[i];
                                        let b1 = ring[(i + 1) % sides];
                                        faces.push(vec![b0, apex, b1]);
                                    }
                                    faces.push(ring);
                                    draw_culled_faces(vp, cam.pos, rect, faces, col, painter, &mut hit_bounds);
                                }
                            }
                        }
                        "LineHandleAdornment" => {
                            let l = num(d, a, "Length", 5.0);
                            if let Some(seg) = clip_project_segment(vp, rect, base.pos, base.apply(Vec3::new(0.0, 0.0, -l))) {
                                if !skip_2d {
                                    painter.line_segment(seg, Stroke::new(num(d, a, "Thickness", 1.0).max(1.0), col));
                                }
                                extend_rect(&mut hit_bounds, seg[0]);
                                extend_rect(&mut hit_bounds, seg[1]);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if let Some(b) = hit_bounds {
                if b.intersects(rect) && alpha > 0.01 && doc::is_a(&class, "HandleAdornment") {
                    self.adorn_screen_rects.push(b);
                }
            }
        }
        let key = self as *const Self as usize;
        let mut map = handle_hits_map().lock().unwrap_or_else(|e| e.into_inner());
        if handle_hits.is_empty() {
            map.remove(&key);
        } else {
            if map.len() > 64 && !map.contains_key(&key) {
                map.clear();
            }
            map.insert(key, handle_hits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, types::Vector3 as RVec3};

    fn make_part_and_adorn(
        class: &str,
        size: Vec3,
        extra: Vec<(&str, Variant)>,
    ) -> (Document, Ref, Ref) {
        let mut d = Document::new_place();
        let ws = d.default_parent();
        let part = d.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Size", Variant::Vector3(RVec3::new(size.x, size.y, size.z))),
        );
        let mut b = InstanceBuilder::new(class).with_property("Adornee", Variant::Ref(part));
        for (k, v) in extra {
            b = b.with_property(k, v);
        }
        let adorn = d.dom.insert(ws, b);
        (d, part, adorn)
    }

    #[test]
    fn clip_project_segment_clips_behind_camera() {
        let mut cam = Camera::default();
        cam.pos = Vec3::new(0.0, 0.0, 0.0);
        cam.yaw = 0.0;
        cam.pitch = 0.0;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let vp = cam.view_proj(rect);
        // Segment going from behind camera to in front along forward direction.
        let fwd = cam.forward();
        let behind = cam.pos - fwd * 10.0;
        let front = cam.pos + fwd * 10.0;
        let seg = clip_project_segment(vp, rect, behind, front).expect("clipped segment");
        assert!(seg[0].x.is_finite() && seg[0].y.is_finite());
        assert!(seg[1].x.is_finite() && seg[1].y.is_finite());
        // Completely behind camera must be culled.
        assert!(clip_project_segment(vp, rect, behind, cam.pos - fwd * 2.0).is_none());
    }

    #[test]
    fn arc_handles_hit_test_hits_ring_but_misses_empty_interior() {
        // Only Z-axis ring (XY plane) so the center is clearly empty space!
        let (d, _part, adorn) = make_part_and_adorn(
            "ArcHandles",
            Vec3::splat(2.0),
            vec![("Axes", Variant::Axes(rbx_dom_weak::types::Axes::Z))],
        );
        let mut cam = Camera::default();
        cam.pos = Vec3::new(0.0, 0.0, 12.0);
        cam.yaw = 0.0;
        cam.pitch = 0.0;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.adorn_roots.insert(adorn);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let painter = ui.painter();
            gui.draw_adornments(&d, &cam, rect, painter, None);
        });
        out.textures_delta.clear();

        // No giant bounding-box rect pushed for ArcHandles.
        assert!(
            gui.adorn_screen_rects.is_empty(),
            "ArcHandles must not push a giant bounding box into adorn_screen_rects"
        );

        let radius = (Vec3::splat(2.0) * 0.5).length() + 2.0;
        // Point on the Z ring at 45 degrees (away from the ±Y grab spheres).
        let ring_world = Vec3::new(radius * 0.7071, radius * 0.7071, 0.0);
        let ring_px = cam.project(rect, ring_world).expect("ring point projects");
        assert!(
            gui.hit_test_handle_adorn(ring_px, false),
            "mouse hit on ArcHandles ring curve should succeed"
        );
        assert!(
            gui.hit_test_handle_adorn(ring_px + egui::vec2(20.0, 0.0), true),
            "touch hit within 28dp slop of ArcHandles ring should succeed"
        );

        // Center of the ring is far from the curve -> must NOT block camera orbit!
        let center_px = cam.project(rect, Vec3::ZERO).expect("center projects");
        assert!(
            !gui.hit_test_handle_adorn(center_px, true),
            "empty space inside ArcHandles ring must not falsely hit"
        );
    }

    #[test]
    fn handles_movement_arrows_hit_shaft_cone_and_tip_accurately() {
        use rbx_dom_weak::types::Faces as F;
        let faces = F::from_bits(F::RIGHT.bits() | F::TOP.bits()).unwrap();
        // Movement style (1), only Right (+X) and Top (+Y) faces.
        let (d, _part, adorn) = make_part_and_adorn(
            "Handles",
            Vec3::splat(2.0),
            vec![
                ("Style", Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1))),
                ("Faces", Variant::Faces(faces)),
            ],
        );
        let mut cam = Camera::default();
        cam.pos = Vec3::new(0.0, 0.0, 14.0);
        cam.yaw = 0.0;
        cam.pitch = 0.0;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let ctx = egui::Context::default();
        let mut gui = Gui::default();
        gui.adorn_roots.insert(adorn);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), ..Default::default() }, |ui| {
            let painter = ui.painter();
            gui.draw_adornments(&d, &cam, rect, painter, None);
        });
        out.textures_delta.clear();

        assert!(gui.adorn_screen_rects.is_empty());

        // +X shaft midpoint (x=1.8), cone base (x=2.65), and tip (x=3.85).
        for x in [1.8_f32, 2.65, 3.85] {
            let px = cam.project(rect, Vec3::new(x, 0.0, 0.0)).expect("arrow point projects");
            assert!(
                gui.hit_test_handle_adorn(px, false),
                "expected mouse hit on +X movement handle at x={x}"
            );
            assert!(
                gui.hit_test_handle_adorn(px + egui::vec2(0.0, 22.0), true),
                "expected touch hit within 28dp slop of +X movement handle at x={x}"
            );
        }

        // Empty diagonal space between +X and +Y arrows (x=3.0, y=3.0) must miss!
        let diag_px = cam.project(rect, Vec3::new(3.0, 3.0, 0.0)).expect("diag projects");
        assert!(
            !gui.hit_test_handle_adorn(diag_px, true),
            "empty space between +X and +Y movement arrows must not falsely hit"
        );
    }
}
