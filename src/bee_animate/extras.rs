//! 3D Viewport & Scene Extensions for **BeeAnimate** running directly on top of
//! `AnimationEditorPlugin`:
//! - **3D Onion Skinning** (past cyan & future amber ghost skeleton frames)
//! - **3D Motion Paths** (world-space arcs + frame-spacing beads)
//! - **Dynamic Prop Parenting** (attach/detach BaseParts to limbs or World Space mid-animation)
//! - **Camera Track + PiP Monitor + Camera Shake + Impact Frames + Hit-Stop**

use std::collections::{BTreeMap, HashMap, HashSet};

use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::Ref;
use rustudio_core::doc::{self, Document};
use rustudio_core::math::{cf_inv, cf_mul, Xform};
use rustudio_render::camera::Camera;
use rustudio_render::render::LineVertex;

use crate::anim_editor::constants::TICK_FREQUENCY;
use crate::anim_editor::curves;
use crate::anim_editor::model::{nearest_frame, Tick, TrackType};
use crate::anim_editor::rig;
use crate::anim_editor::state::EditorState;
use crate::bee_animate::ops::ticks_per_frame;

// ============================================================================
// Onion Skinning & Motion Paths
// ============================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OnionSkinConfig {
    pub enabled: bool,
    pub before_count: u8,
    pub after_count: u8,
    pub frame_step: u8,
    pub opacity: f32,
    pub solid: bool,
    pub past: [u8; 3],
    pub future: [u8; 3],
}

impl Default for OnionSkinConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            before_count: 2,
            after_count: 2,
            frame_step: 2,
            opacity: 0.27,
            solid: true,
            past: [58, 196, 241],
            future: [255, 163, 62],
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MotionPathConfig {
    pub enabled: bool,
    pub show_all_effectors: bool,
    pub show_dots: bool,
    pub range_frames: u32,
}

impl Default for MotionPathConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            show_all_effectors: false,
            show_dots: true,
            range_frames: 60,
        }
    }
}

/// Evaluates `EditorState::animation_data` at `tick` into `(root_delta, transforms)` without mutating `Document`.
pub fn sample_rig_world_at(
    state: &EditorState,
    doc: &Document,
    tick: Tick,
) -> HashMap<String, Xform> {
    let mut transforms = HashMap::new();
    let mut root_delta = None;
    if let Some(root) = state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
    {
        for (name, tr) in &root.tracks {
            if tr.track_type == TrackType::Facs {
                continue;
            }
            if let Some(xf) = curves::evaluate_cframe_track(tr, tick) {
                if state.rig_cache.root_part_name.as_deref() == Some(name.as_str()) {
                    root_delta = Some(xf);
                } else {
                    transforms.insert(name.clone(), xf);
                }
            }
        }
    }
    rig::compute_rig_fk_world(doc, &state.rig_cache, root_delta, &transforms)
}

pub fn append_onion_and_path_lines(
    state: &EditorState,
    onion: &OnionSkinConfig,
    paths: &MotionPathConfig,
    doc: &Document,
    lines: &mut Vec<LineVertex>,
) {
    if state.rig_cache.root_ref.is_none() || state.animation_data.is_none() {
        return;
    }
    let fps = state.frame_rate.max(1);
    let tpf = ticks_per_frame(fps);
    let cur_f =
        ((state.playback.playhead as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
    let end_tick = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length);
    let max_f = ((end_tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;

    if onion.enabled && !onion.solid {
        let step = (onion.frame_step as i32).max(1);
        for i in 1..=(onion.before_count as i32) {
            let f = cur_f - i * step;
            if f >= 0 {
                let t = nearest_frame(f * tpf, fps);
                let world = sample_rig_world_at(state, doc, t);
                let fade = 1.0 - ((i - 1) as f32) / (onion.before_count.max(1) as f32 + 0.5);
                let alpha = (onion.opacity * fade).clamp(0.12, 0.9);
                push_skeleton(
                    &state.rig_cache,
                    &world,
                    ghost_color(onion.past, alpha),
                    lines,
                );
            }
        }
        for i in 1..=(onion.after_count as i32) {
            let f = cur_f + i * step;
            if f <= max_f {
                let t = nearest_frame(f * tpf, fps);
                let world = sample_rig_world_at(state, doc, t);
                let fade = 1.0 - ((i - 1) as f32) / (onion.after_count.max(1) as f32 + 0.5);
                let alpha = (onion.opacity * fade).clamp(0.12, 0.9);
                push_skeleton(
                    &state.rig_cache,
                    &world,
                    ghost_color(onion.future, alpha),
                    lines,
                );
            }
        }
    }

    if paths.enabled {
        let half = (paths.range_frames / 2).max(8) as i32;
        let start_f = (cur_f - half).max(0);
        let end_f = (cur_f + half).min(max_f.max(1));
        let mut parts: Vec<String> = if paths.show_all_effectors {
            [
                "LeftHand",
                "RightHand",
                "LeftFoot",
                "RightFoot",
                "Head",
                "Left Arm",
                "Right Arm",
            ]
            .iter()
            .filter(|&&n| state.rig_cache.joints_by_part.contains_key(n))
            .map(|&n| n.to_string())
            .collect()
        } else {
            state
                .selected_tracks
                .iter()
                .filter_map(|p| p.first().cloned())
                .collect()
        };
        parts.sort();
        parts.dedup();
        if end_f > start_f && !parts.is_empty() {
            let mut trails: HashMap<String, Vec<Vec3>> = HashMap::new();
            for f in start_f..=end_f {
                let t = nearest_frame(f * tpf, fps);
                let world = sample_rig_world_at(state, doc, t);
                for p in &parts {
                    if let Some(xf) = world.get(p) {
                        trails.entry(p.clone()).or_default().push(xf.pos);
                    }
                }
            }
            for pts in trails.values() {
                for i in 0..pts.len().saturating_sub(1) {
                    let frac = i as f32 / (pts.len() - 1).max(1) as f32;
                    let col = if frac < 0.5 {
                        [0.30, 0.72, 0.94, 0.85]
                    } else {
                        [0.94, 0.62, 0.28, 0.85]
                    };
                    lines.push(LineVertex {
                        pos: pts[i].to_array(),
                        color: col,
                    });
                    lines.push(LineVertex {
                        pos: pts[i + 1].to_array(),
                        color: col,
                    });
                }
            }
        }
    }
}

fn ghost_color([r, g, b]: [u8; 3], alpha: f32) -> [f32; 4] {
    [r as f32 / 255., g as f32 / 255., b as f32 / 255., alpha]
}

fn push_skeleton(
    rig_cache: &crate::anim_editor::state::RigCache,
    world: &HashMap<String, Xform>,
    color: [f32; 4],
    lines: &mut Vec<LineVertex>,
) {
    for (part_name, joint) in &rig_cache.joints_by_part {
        let Some(p1) = world.get(part_name) else {
            continue;
        };
        let Some(p0_name) = joint.part0_name.as_deref() else {
            continue;
        };
        let Some(p0) = world.get(p0_name) else {
            continue;
        };
        lines.push(LineVertex {
            pos: p0.pos.to_array(),
            color,
        });
        lines.push(LineVertex {
            pos: p1.pos.to_array(),
            color,
        });
    }
}

pub fn draw_motion_path_dots(
    painter: &Painter,
    rect: Rect,
    cam: &Camera,
    doc: &Document,
    state: &EditorState,
    paths: &MotionPathConfig,
) {
    if !paths.enabled || !paths.show_dots || state.rig_cache.root_ref.is_none() {
        return;
    }
    let Some(part) = state
        .selected_tracks
        .last()
        .and_then(|p| p.first())
        .cloned()
    else {
        return;
    };
    let fps = state.frame_rate.max(1);
    let tpf = ticks_per_frame(fps);
    let cur_f =
        ((state.playback.playhead as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
    let end_tick = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length);
    let max_f = ((end_tick as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32;
    let half = (paths.range_frames / 2).max(8) as i32;
    let start_f = (cur_f - half).max(0);
    let end_f = (cur_f + half).min(max_f.max(1));

    let keyed_frames: HashSet<i32> = state
        .animation_data
        .as_ref()
        .and_then(|d| d.instances.get("Root"))
        .and_then(|i| i.tracks.get(&part))
        .map(|tr| {
            tr.data
                .keys()
                .map(|&t| ((t as f64) * (fps as f64) / (TICK_FREQUENCY as f64)).round() as i32)
                .collect()
        })
        .unwrap_or_default();

    for f in start_f..=end_f {
        let t = nearest_frame(f * tpf, fps);
        let world = sample_rig_world_at(state, doc, t);
        if let Some(xf) = world.get(&part) {
            if let Some(px) = cam.project(rect, xf.pos) {
                let (rad, col) = if f == cur_f {
                    (3.8, rustudio_engine::theme::select())
                } else if keyed_frames.contains(&f) {
                    (3.0, Color32::WHITE)
                } else if f < cur_f {
                    (1.6, Color32::from_rgb(76, 178, 224))
                } else {
                    (1.6, Color32::from_rgb(232, 148, 76))
                };
                painter.circle_filled(px, rad, col);
            }
        }
    }
}

// ============================================================================
// Dynamic Prop Parenting (Attach / Detach Mid-Animation)
// ============================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PropParentSwitch {
    pub tick: Tick,
    pub parent_part: Option<String>,
    #[serde(with = "crate::anim_editor::model::xform_wire")]
    pub offset: Xform,
}

#[derive(Debug, Clone)]
pub struct AnimatedProp {
    pub name: String,
    pub part_ref: Ref,
    pub initial_cframe: Xform,
    pub switches: Vec<PropParentSwitch>,
}

impl AnimatedProp {
    pub fn evaluate_world(&self, rig_world: &HashMap<String, Xform>, tick: Tick) -> Xform {
        if let Some(sw) = self
            .switches
            .iter()
            .filter(|s| s.tick <= tick)
            .max_by_key(|s| s.tick)
        {
            if let Some(parent_part) = &sw.parent_part {
                if let Some(pw) = rig_world.get(parent_part) {
                    return cf_mul(pw, &sw.offset);
                }
            }
            return sw.offset;
        }
        self.initial_cframe
    }

    pub fn switch_parent(
        &mut self,
        rig_world: &HashMap<String, Xform>,
        tick: Tick,
        new_parent: Option<String>,
    ) {
        let cur_world = self.evaluate_world(rig_world, tick);
        let offset = match &new_parent {
            Some(pname) => match rig_world.get(pname) {
                Some(pw) => cf_mul(&cf_inv(pw), &cur_world),
                None => cur_world,
            },
            None => cur_world,
        };
        self.switches.retain(|s| s.tick != tick);
        self.switches.push(PropParentSwitch {
            tick,
            parent_part: new_parent,
            offset,
        });
        self.switches.sort_by_key(|s| s.tick);
    }
}

pub fn step_animated_props(doc: &mut Document, state: &EditorState, props: &[AnimatedProp]) {
    if props.is_empty() {
        return;
    }
    let rig_world = sample_rig_world_at(state, doc, state.playback.playhead);
    for prop in props {
        if !doc.exists(prop.part_ref) {
            continue;
        }
        let world = prop.evaluate_world(&rig_world, state.playback.playhead);
        doc.set_visual_part_cframe(prop.part_ref, world);
    }
}

pub fn reset_animated_props(doc: &mut Document, props: &[AnimatedProp]) {
    for prop in props {
        doc.clear_visual_part_cframe(prop.part_ref);
    }
}

pub fn add_selected_prop(doc: &Document, props: &mut Vec<AnimatedProp>) -> Option<String> {
    let &sel = doc.selection.first()?;
    let part_ref = if doc.class_of(sel).is_some_and(|c| doc::is_a(&c, "BasePart")) {
        Some(sel)
    } else if doc.class_of(sel).as_deref() == Some("Model") {
        doc.dom.get_by_ref(sel).and_then(|m| {
            m.children()
                .iter()
                .copied()
                .find(|&c| doc.class_of(c).is_some_and(|cl| doc::is_a(&cl, "BasePart")))
        })
    } else {
        None
    }?;
    if props.iter().any(|p| p.part_ref == part_ref) {
        return None;
    }
    let name = doc
        .dom
        .get_by_ref(part_ref)
        .map(|i| i.name.clone())
        .unwrap_or_else(|| "Prop".to_string());
    let initial_cframe = doc::xform_of(doc, part_ref).unwrap_or(Xform {
        pos: Vec3::ZERO,
        rot: Mat3::IDENTITY,
    });
    props.push(AnimatedProp {
        name: name.clone(),
        part_ref,
        initial_cframe,
        switches: Vec::new(),
    });
    Some(name)
}

// ============================================================================
// Camera Track + PiP Preview + Camera Shake + Impact Frames + Hit-Stop
// ============================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CameraKey {
    #[serde(with = "crate::anim_editor::model::vec3_wire")]
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_deg: f32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ShakeEvent {
    pub tick: Tick,
    pub duration_frames: u32,
    pub intensity: f32,
    pub frequency: f32,
    pub seed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ImpactStyle {
    WhiteFlash,
    InvertFlash,
    DarkImpact,
}

impl ImpactStyle {
    pub const ALL: &'static [ImpactStyle] = &[
        ImpactStyle::WhiteFlash,
        ImpactStyle::InvertFlash,
        ImpactStyle::DarkImpact,
    ];
    pub fn label(self) -> &'static str {
        match self {
            ImpactStyle::WhiteFlash => "White Flash",
            ImpactStyle::InvertFlash => "Invert Flash",
            ImpactStyle::DarkImpact => "Dark Impact",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImpactEvent {
    pub tick: Tick,
    pub duration_frames: u32,
    pub style: ImpactStyle,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct CameraFxState {
    pub enabled: bool,
    pub pip_preview: bool,
    pub lock_viewport: bool,
    pub keys: BTreeMap<Tick, CameraKey>,
    pub easing: BTreeMap<Tick, [f32; 2]>,
    pub shakes: Vec<ShakeEvent>,
    pub impacts: Vec<ImpactEvent>,
}

#[derive(Debug, Clone, Copy)]
pub struct EvalCam {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub fov_deg: f32,
    pub shake: Vec3,
    pub impact: Option<(ImpactStyle, f32)>,
}

pub fn evaluate_camera_fx(fx: &CameraFxState, tick: Tick, fps: u32) -> Option<EvalCam> {
    let tpf = ticks_per_frame(fps).max(1);
    let mut shake = Vec3::ZERO;
    let mut sy = 0.0f32;
    let mut sp = 0.0f32;
    for sh in &fx.shakes {
        let dur = (sh.duration_frames.max(1) as i32) * tpf;
        if tick >= sh.tick && tick < sh.tick + dur {
            let p = (tick - sh.tick) as f32 / dur as f32;
            let decay = (1.0 - p) * (1.0 - p);
            let secs = (tick - sh.tick) as f32 / (TICK_FREQUENCY as f32);
            let w = secs * sh.frequency * std::f32::consts::TAU;
            let s = sh.seed as f32 * 1.37;
            let amp = sh.intensity * decay;
            shake.x += (w + s).sin() * amp * 0.45;
            shake.y += (w * 1.31 + s * 2.1).cos() * amp * 0.45;
            sy += (w * 1.13 + s).sin() * amp * 0.03;
            sp += (w * 0.91 + s * 1.7).cos() * amp * 0.025;
        }
    }

    let mut impact = None;
    for imp in &fx.impacts {
        let dur = (imp.duration_frames.max(1) as i32) * tpf;
        if tick >= imp.tick && tick < imp.tick + dur {
            let p = (tick - imp.tick) as f32 / dur as f32;
            impact = Some((imp.style, (1.0 - p * 0.35).clamp(0.0, 1.0)));
            break;
        }
    }

    if fx.keys.is_empty() && shake.length_squared() < 1e-8 && impact.is_none() {
        return None;
    }

    let base = if let Some(exact) = fx.keys.get(&tick) {
        exact.clone()
    } else {
        match (
            fx.keys.range(..=tick).next_back(),
            fx.keys.range(tick..).next(),
        ) {
            (Some((_, k0)), None) => k0.clone(),
            (None, Some((_, k1))) => k1.clone(),
            (Some((&t0, k0)), Some((&t1, k1))) if t1 > t0 => {
                let a = (tick - t0) as f32 / (t1 - t0) as f32;
                let smooth = camera_curve(a, fx.easing.get(&t0).copied().unwrap_or([0., 1.]));
                CameraKey {
                    pos: k0.pos.lerp(k1.pos, smooth),
                    yaw: k0.yaw
                        + ((k1.yaw - k0.yaw + std::f32::consts::PI)
                            .rem_euclid(std::f32::consts::TAU)
                            - std::f32::consts::PI)
                            * smooth,
                    pitch: k0.pitch + (k1.pitch - k0.pitch) * smooth,
                    fov_deg: k0.fov_deg + (k1.fov_deg - k0.fov_deg) * smooth,
                }
            }
            _ => CameraKey {
                pos: Vec3::new(0.0, 5.0, 12.0),
                yaw: 0.0,
                pitch: -0.15,
                fov_deg: 70.0,
            },
        }
    };

    Some(EvalCam {
        pos: base.pos + shake,
        yaw: base.yaw + sy,
        pitch: (base.pitch + sp).clamp(-1.52, 1.52),
        fov_deg: base.fov_deg.clamp(15.0, 120.0),
        shake,
        impact,
    })
}

pub fn draw_camera_fx_overlays(
    painter: &Painter,
    rect: Rect,
    _doc: &Document,
    state: &EditorState,
    fx: &CameraFxState,
    monitor: Option<egui::TextureId>,
) {
    if !fx.enabled {
        return;
    }
    let eval = evaluate_camera_fx(fx, state.playback.playhead, state.frame_rate);
    if let Some(ec) = eval {
        if let Some((style, strength)) = ec.impact {
            let alpha = (strength * 165.0).clamp(0.0, 195.0) as u8;
            let col = match style {
                ImpactStyle::WhiteFlash => Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
                ImpactStyle::InvertFlash => {
                    Color32::from_rgba_unmultiplied(20, 220, 255, alpha / 2)
                }
                ImpactStyle::DarkImpact => Color32::from_rgba_unmultiplied(8, 8, 12, alpha),
            };
            painter.rect_filled(rect, CornerRadius::ZERO, col);
        }
    }

    if !fx.enabled || !fx.pip_preview {
        return;
    }
    let pip_w = (rect.width() * 0.28).clamp(144.0, 288.0);
    let pip_h = pip_w * 9.0 / 16.0;
    if rect.width() < pip_w + 24.0 || rect.height() < pip_h + 96.0 {
        return;
    }
    let pip_rect = Rect::from_min_size(
        Pos2::new(rect.max.x - pip_w - 12.0, rect.min.y + 92.0),
        Vec2::new(pip_w, pip_h),
    );
    painter.rect_filled(
        pip_rect,
        CornerRadius::same(3),
        Color32::from_rgba_unmultiplied(18, 19, 24, 228),
    );
    painter.rect_stroke(
        pip_rect,
        CornerRadius::same(3),
        Stroke::new(1.0, rustudio_engine::theme::divider()),
        egui::StrokeKind::Inside,
    );

    if let Some(id) = monitor {
        painter.image(
            id,
            pip_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.)),
            Color32::WHITE,
        );
    }
    if let Some(ec) = eval {
        painter.rect_filled(
            Rect::from_min_size(pip_rect.min, Vec2::new(66., 19.)),
            2.,
            Color32::from_black_alpha(180),
        );
        painter.text(
            Pos2::new(pip_rect.min.x + 6.0, pip_rect.min.y + 4.0),
            Align2::LEFT_TOP,
            format!("CAM {:.0}°", ec.fov_deg),
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    }
}

pub fn camera_curve(t: f32, [a, b]: [f32; 2]) -> f32 {
    let u = 1. - t;
    3. * u * u * t * a + 3. * u * t * t * b + t * t * t
}
