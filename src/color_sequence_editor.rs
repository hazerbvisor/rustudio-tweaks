//! Roblox Studio-style floating `ColorSequence` gradient editor.
//!
//! Opens from the color swatch or `...` button on any `Variant::ColorSequence`
//! property in the Properties panel (e.g. `ParticleEmitter.Color`,
//! `Beam.Color`, `Trail.Color`, `UIGradient.Color`).
//!
//! Features:
//! - Draggable floating window titled `<ClassName> "<Name>" <PropertyName>`.
//! - Smooth linear RGB gradient preview bar (`egui::epaint::Mesh` per stop
//!   pair); click anywhere on the bar to insert an interpolated stop (up to
//!   Roblox's 20-keypoint cap).
//! - Draggable pin handles underneath the gradient bar (endpoints locked at
//!   `0.0` and `1.0`, interior stops clamped between neighbors by
//!   `MIN_STOP_GAP = 0.001`).
//! - Selected stop controls: embedded 16x16 bilinear SV square, 6-segment Hue
//!   bar, color swatch, `R`/`G`/`B`/`Hex`, `Time` (disabled for endpoints),
//!   `Delete` (interior stops only), `Reset` (2-stop white), and `Close`.
//! - Live preview during drags with single-Undo-step commit on release, plus
//!   external Undo/Redo sync via `last_journal`.

use egui::{Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::{Color3, ColorSequence, ColorSequenceKeypoint, Ref, Variant};

use crate::color_editors::parse_hex;
use crate::properties::{fmt_num, text as prop_text};

/// Maximum keypoints allowed by Roblox for a `ColorSequence`.
pub const MAX_KEYPOINTS: usize = 20;

/// Minimum time separation enforced between adjacent stops when moving an
/// interior stop.
pub const MIN_STOP_GAP: f32 = 0.001;

const BAR_PAD_X: f32 = 10.0;
const BAR_HEIGHT: f32 = 28.0;
const PIN_BAND_HEIGHT: f32 = 22.0;
const PIN_HIT_RADIUS: f32 = 10.0;
const SV_GRID_STEPS: usize = 16;
const UI_FONT: f32 = 12.0;

const PANEL_BG: Color32 = Color32::from_rgb(28, 30, 36);
const BORDER_COLOR: Color32 = Color32::from_rgb(56, 59, 70);
const DIM_TEXT: Color32 = Color32::from_rgb(138, 142, 154);
const SELECTED_ACCENT: Color32 = Color32::from_rgb(25, 153, 255);
const PIN_BORDER: Color32 = Color32::from_rgb(190, 194, 206);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldId {
    R,
    G,
    B,
    Hex,
    Time,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    Stop(usize),
    SvSquare,
    HueBar,
}

struct DragState {
    kind: DragKind,
    originals: Vec<(Ref, Option<Variant>)>,
    changed: bool,
}

/// Property-mutation intent emitted by `ColorSequenceEditor::ui` each frame.
#[derive(Clone, Debug)]
pub enum EditorAction {
    None,
    /// Live update while dragging a stop, SV square, or hue bar.
    Live(ColorSequence),
    /// End of a drag: commit as a single Undo step from `originals`.
    CommitDrag {
        originals: Vec<(Ref, Option<Variant>)>,
        sequence: ColorSequence,
    },
    /// Discrete edit (Delete, Reset, or committed numeric/hex text input).
    CommitDiscrete(ColorSequence),
}

/// Output of drawing one frame of `ColorSequenceEditor`.
pub struct EditorOutput {
    pub open: bool,
    pub action: EditorAction,
}

fn clamp_unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

fn clamp_color3(c: Color3) -> Color3 {
    Color3::new(clamp_unit(c.r), clamp_unit(c.g), clamp_unit(c.b))
}

fn color3_to_u8(c: Color3) -> [u8; 3] {
    [
        (clamp_unit(c.r) * 255.0).round() as u8,
        (clamp_unit(c.g) * 255.0).round() as u8,
        (clamp_unit(c.b) * 255.0).round() as u8,
    ]
}

fn u8_to_color3(rgb: [u8; 3]) -> Color3 {
    Color3::new(rgb[0] as f32 / 255.0, rgb[1] as f32 / 255.0, rgb[2] as f32 / 255.0)
}

fn color3_to_c32(c: Color3) -> Color32 {
    let [r, g, b] = color3_to_u8(c);
    Color32::from_rgb(r, g, b)
}

fn color3_near(a: Color3, b: Color3) -> bool {
    (a.r - b.r).abs() <= 1e-5 && (a.g - b.g).abs() <= 1e-5 && (a.b - b.b).abs() <= 1e-5
}

fn color3_to_hsv(c: Color3) -> (f32, f32, f32) {
    let r = clamp_unit(c.r);
    let g = clamp_unit(c.g);
    let b = clamp_unit(c.b);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = max;
    let s = if max > 1e-6 { d / max } else { 0.0 };
    let mut h = if d <= 1e-6 {
        0.0
    } else if (max - r).abs() <= 1e-6 {
        60.0 * (((g - b) / d) % 6.0)
    } else if (max - g).abs() <= 1e-6 {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    (h % 360.0, s, v)
}

fn hsv_to_color3(h: f32, s: f32, v: f32) -> Color3 {
    let h = if h.is_finite() { h.rem_euclid(360.0) } else { 0.0 };
    let s = clamp_unit(s);
    let v = clamp_unit(v);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color3::new(r + m, g + m, b + m)
}

/// Normalizes a `ColorSequence` to sorted keypoints with valid times and RGB
/// channels, endpoints pinned at `0.0` and `1.0`, and at most `MAX_KEYPOINTS`.
pub fn normalize_keypoints(seq: &ColorSequence) -> Vec<ColorSequenceKeypoint> {
    let mut kps: Vec<ColorSequenceKeypoint> = seq
        .keypoints
        .iter()
        .map(|k| ColorSequenceKeypoint::new(clamp_unit(k.time), clamp_color3(k.color)))
        .collect();

    if kps.is_empty() {
        let white = Color3::new(1.0, 1.0, 1.0);
        return vec![
            ColorSequenceKeypoint::new(0.0, white),
            ColorSequenceKeypoint::new(1.0, white),
        ];
    }
    if kps.len() == 1 {
        let c = kps[0].color;
        return vec![
            ColorSequenceKeypoint::new(0.0, c),
            ColorSequenceKeypoint::new(1.0, c),
        ];
    }

    kps.sort_by(|a, b| a.time.total_cmp(&b.time));
    if kps.len() > MAX_KEYPOINTS {
        let last = *kps.last().unwrap();
        kps.truncate(MAX_KEYPOINTS - 1);
        kps.push(last);
    }
    kps[0].time = 0.0;
    let last_idx = kps.len() - 1;
    kps[last_idx].time = 1.0;
    kps
}

/// Evaluates linear RGB color at normalized `time` in `0.0..=1.0`.
pub fn sample_color(keypoints: &[ColorSequenceKeypoint], time: f32) -> Color3 {
    let t = clamp_unit(time);
    let Some(first) = keypoints.first() else {
        return Color3::new(1.0, 1.0, 1.0);
    };
    if keypoints.len() == 1 || t <= first.time {
        return first.color;
    }
    let last = keypoints.last().unwrap();
    if t >= last.time {
        return last.color;
    }
    for w in keypoints.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if t <= b.time {
            let span = b.time - a.time;
            let alpha = if span > 1e-6 { ((t - a.time) / span).clamp(0.0, 1.0) } else { 0.0 };
            return Color3::new(
                a.color.r + (b.color.r - a.color.r) * alpha,
                a.color.g + (b.color.g - a.color.g) * alpha,
                a.color.b + (b.color.b - a.color.b) * alpha,
            );
        }
    }
    last.color
}

/// Floating draggable Roblox Studio-style `ColorSequence` gradient editor state.
pub struct ColorSequenceEditor {
    /// Target instances edited by this window (all selected instances having `prop`).
    pub targets: Vec<Ref>,
    /// Primary target's Roblox class name.
    pub class_name: String,
    /// Primary target's display name.
    pub instance_name: String,
    /// Property name (e.g. `"Color"`).
    pub prop: String,
    /// Window title: `<ClassName> "<Name>" <PropertyName>`.
    pub title: String,
    /// Current editable keypoints (`2..=20`, sorted by time, endpoints at `0.0` and `1.0`).
    pub keypoints: Vec<ColorSequenceKeypoint>,
    /// Index of the currently selected stop.
    pub selected: usize,
    /// Current HSV `(hue 0..360, sat 0..1, val 0..1)` for the selected stop.
    hsv: (f32, f32, f32),
    /// Active drag state (stop pin, SV square, or Hue bar).
    drag: Option<DragState>,
    /// Active text edit field buffer.
    edit_field: Option<(FieldId, String)>,
    /// Last observed `doc.journal_end()`, for external Undo/Redo sync.
    pub last_journal: u64,
    /// Frame when this editor was opened.
    pub opened_frame: u64,
}

impl ColorSequenceEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        targets: Vec<Ref>,
        class_name: String,
        instance_name: String,
        prop: String,
        current: &ColorSequence,
        journal_end: u64,
        opened_frame: u64,
    ) -> Self {
        let keypoints = normalize_keypoints(current);
        let hsv = color3_to_hsv(keypoints[0].color);
        let title = format!("{class_name} \"{instance_name}\" {prop}");
        Self {
            targets,
            class_name,
            instance_name,
            prop,
            title,
            keypoints,
            selected: 0,
            hsv,
            drag: None,
            edit_field: None,
            last_journal: journal_end,
            opened_frame,
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn set_instance_name(&mut self, name: String) {
        self.instance_name = name;
        self.title = format!("{} \"{}\" {}", self.class_name, self.instance_name, self.prop);
    }

    /// Synchronizes editor state from an external document change (e.g. Undo/Redo
    /// or inline text edit in the Properties panel).
    pub fn sync_from_external(&mut self, seq: &ColorSequence) {
        self.keypoints = normalize_keypoints(seq);
        self.selected = self.selected.min(self.keypoints.len().saturating_sub(1));
        self.sync_hsv_from_selected(false);
        self.edit_field = None;
    }

    /// Builds a sorted `ColorSequence` from the current stops.
    pub fn sequence(&self) -> ColorSequence {
        let mut keypoints = self.keypoints.clone();
        keypoints.sort_by(|a, b| a.time.total_cmp(&b.time));
        if let Some(first) = keypoints.first_mut() {
            first.time = 0.0;
        }
        if let Some(last) = keypoints.last_mut() {
            last.time = 1.0;
        }
        ColorSequence { keypoints }
    }

    /// Returns true if `idx` is the first (`time == 0`) or last (`time == 1`) endpoint.
    pub fn is_endpoint(&self, idx: usize) -> bool {
        idx == 0 || idx + 1 >= self.keypoints.len()
    }

    /// Whether the currently selected stop can be deleted.
    pub fn can_delete_selected(&self) -> bool {
        self.keypoints.len() > 2 && !self.is_endpoint(self.selected)
    }

    fn sync_hsv_from_selected(&mut self, preserve_hue_on_grey: bool) {
        let sel = self.selected.min(self.keypoints.len().saturating_sub(1));
        let (h, s, v) = color3_to_hsv(self.keypoints[sel].color);
        let hue = if preserve_hue_on_grey && s <= 1e-5 { self.hsv.0 } else { h };
        self.hsv = (hue, s, v);
    }

    /// Selects stop `idx` and updates the color picker HSV to match it.
    pub fn select_stop(&mut self, idx: usize) {
        if idx < self.keypoints.len() && self.selected != idx {
            self.selected = idx;
            self.sync_hsv_from_selected(false);
            self.edit_field = None;
        }
    }

    /// Inserts an interpolated stop at `time` (clamped inside `[MIN_STOP_GAP, 1 - MIN_STOP_GAP]`),
    /// maintaining sorted order and the 20-keypoint cap. Returns the new index.
    pub fn insert_stop(&mut self, time: f32) -> Option<usize> {
        if self.keypoints.len() >= MAX_KEYPOINTS {
            return None;
        }
        let t = if time.is_finite() {
            time.clamp(MIN_STOP_GAP, 1.0 - MIN_STOP_GAP)
        } else {
            0.5
        };
        let color = sample_color(&self.keypoints, t);
        let kp = ColorSequenceKeypoint::new(t, color);
        let last = self.keypoints.len() - 1;
        let idx = self.keypoints[1..last]
            .iter()
            .position(|k| k.time > t)
            .map(|p| p + 1)
            .unwrap_or(last);
        self.keypoints.insert(idx, kp);
        self.selected = idx;
        self.sync_hsv_from_selected(false);
        self.edit_field = None;
        Some(idx)
    }

    /// Moves stop `idx` during a drag. Endpoints stay locked at `0.0` and `1.0`;
    /// interior stops are clamped between neighbors by `MIN_STOP_GAP`.
    pub fn move_stop(&mut self, idx: usize, time: f32) -> bool {
        if idx >= self.keypoints.len() || self.is_endpoint(idx) || !time.is_finite() {
            return false;
        }
        let prev = self.keypoints[idx - 1].time;
        let next = self.keypoints[idx + 1].time;
        let lo = prev + MIN_STOP_GAP;
        let hi = next - MIN_STOP_GAP;
        let new_t = if lo <= hi {
            time.clamp(lo, hi)
        } else {
            (prev + next) * 0.5
        };
        if (new_t - self.keypoints[idx].time).abs() <= 1e-6 {
            return false;
        }
        self.keypoints[idx].time = new_t;
        true
    }

    /// Sets stop `idx`'s time from the `Time` text field. Disabled for endpoints.
    /// Re-sorts interior stops if needed and keeps `selected` tracking the moved stop.
    pub fn set_stop_time(&mut self, idx: usize, time: f32) -> bool {
        if idx >= self.keypoints.len() || self.is_endpoint(idx) || !time.is_finite() {
            return false;
        }
        let new_t = time.clamp(MIN_STOP_GAP, 1.0 - MIN_STOP_GAP);
        if (new_t - self.keypoints[idx].time).abs() <= 1e-6 {
            return false;
        }
        let mut kp = self.keypoints.remove(idx);
        kp.time = new_t;
        let last = self.keypoints.len() - 1;
        let new_idx = self.keypoints[1..last]
            .iter()
            .position(|k| k.time > new_t)
            .map(|p| p + 1)
            .unwrap_or(last);
        self.keypoints.insert(new_idx, kp);
        if self.selected == idx {
            self.selected = new_idx;
        }
        true
    }

    /// Updates the selected stop's color from a `Color3`.
    pub fn set_selected_color(&mut self, color: Color3) -> bool {
        let sel = self.selected.min(self.keypoints.len().saturating_sub(1));
        let c = clamp_color3(color);
        if color3_near(self.keypoints[sel].color, c) {
            return false;
        }
        self.keypoints[sel].color = c;
        self.sync_hsv_from_selected(true);
        true
    }

    /// Updates the selected stop's color from 8-bit RGB channels.
    pub fn set_selected_rgb(&mut self, rgb: [u8; 3]) -> bool {
        self.set_selected_color(u8_to_color3(rgb))
    }

    /// Updates the selected stop's color from HSV `(0..360, 0..1, 0..1)`.
    pub fn set_selected_hsv(&mut self, h: f32, s: f32, v: f32) -> bool {
        let sel = self.selected.min(self.keypoints.len().saturating_sub(1));
        let h = if h.is_finite() { h.rem_euclid(360.0) } else { 0.0 };
        let s = clamp_unit(s);
        let v = clamp_unit(v);
        self.hsv = (h, s, v);
        let c = hsv_to_color3(h, s, v);
        if color3_near(self.keypoints[sel].color, c) {
            return false;
        }
        self.keypoints[sel].color = c;
        true
    }

    /// Deletes the currently selected stop if it is an interior stop.
    pub fn delete_selected(&mut self) -> bool {
        if !self.can_delete_selected() {
            return false;
        }
        self.keypoints.remove(self.selected);
        self.selected = self.selected.min(self.keypoints.len() - 1);
        self.sync_hsv_from_selected(false);
        self.edit_field = None;
        true
    }

    /// Resets the gradient to a 2-stop solid white sequence.
    pub fn reset(&mut self) {
        let white = Color3::new(1.0, 1.0, 1.0);
        self.keypoints = vec![
            ColorSequenceKeypoint::new(0.0, white),
            ColorSequenceKeypoint::new(1.0, white),
        ];
        self.selected = 0;
        self.hsv = (0.0, 0.0, 1.0);
        self.drag = None;
        self.edit_field = None;
    }

    /// Draws the floating window and returns whether it stays open plus any
    /// property mutation action to apply to the document.
    pub fn ui(
        &mut self,
        ctx: &egui::Context,
        frame_no: u64,
        mut capture_originals: impl FnMut() -> Vec<(Ref, Option<Variant>)>,
    ) -> EditorOutput {
        let mut open = true;
        let mut close_clicked = false;
        let mut action = EditorAction::None;
        let had_edit_field = self.edit_field.is_some();

        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let screen = ctx.content_rect();
        let avail = (screen.size() - Vec2::new(16.0, 24.0)).max(Vec2::new(260.0, 240.0));
        let default_sz = if mobile {
            Vec2::new(470.0, 355.0).min(avail)
        } else {
            Vec2::new(470.0, 355.0)
        };
        let min_sz = if mobile {
            Vec2::new(280.0, 240.0).min(avail)
        } else {
            Vec2::new(430.0, 330.0)
        };
        let mut win = egui::Window::new(&self.title)
            .id(egui::Id::new("color_sequence_editor"))
            .collapsible(false)
            .resizable(true)
            .default_size(default_sz)
            .min_size(min_sz)
            .open(&mut open);
        if mobile {
            win = win
                .order(egui::Order::Foreground)
                .max_size(avail)
                .default_pos(screen.center() - default_sz * 0.5);
        }
        win.show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                // Top: gradient preview bar + pin handles underneath.
                let track_w = ui.available_width().max(200.0);
                let track_h = BAR_HEIGHT + PIN_BAND_HEIGHT;
                let (track_rect, track_resp) =
                    ui.allocate_exact_size(Vec2::new(track_w, track_h), Sense::click_and_drag());
                let bar_rect = Rect::from_min_size(
                    Pos2::new(track_rect.min.x + BAR_PAD_X, track_rect.min.y),
                    Vec2::new((track_w - BAR_PAD_X * 2.0).max(40.0), BAR_HEIGHT),
                );
                self.handle_gradient_input(ui, track_rect, bar_rect, &track_resp, &mut capture_originals, &mut action);
                self.paint_gradient_and_pins(ui, track_rect, bar_rect, track_resp.hover_pos());

                // X-axis Time tick labels (0 .. 1).
                let (tick_rect, _) = ui.allocate_exact_size(Vec2::new(track_w, 14.0), Sense::hover());
                let tp = ui.painter();
                for i in 0..=5 {
                    let t = i as f32 * 0.2;
                    let x = bar_rect.min.x + t * bar_rect.width();
                    let align = if i == 0 {
                        egui::Align2::LEFT_CENTER
                    } else if i == 5 {
                        egui::Align2::RIGHT_CENTER
                    } else {
                        egui::Align2::CENTER_CENTER
                    };
                    tp.text(
                        Pos2::new(x, tick_rect.center().y),
                        align,
                        fmt_num(t as f64),
                        FontId::proportional(11.0),
                        DIM_TEXT,
                    );
                }

                ui.separator();

                // Middle: embedded 16x16 bilinear SV square + 6-segment Hue bar + RGB/Hex/Time controls.
                let narrow = ui.available_width() < 400.0;
                let picker_h = if narrow {
                    (ui.available_width() * 0.36).clamp(112.0, 152.0)
                } else {
                    168.0
                };
                let ch_w = if narrow { 30.0 } else { 40.0 };
                ui.horizontal(|ui| {
                    // 16x16 bilinear SV square.
                    let (sv_rect, sv_resp) =
                        ui.allocate_exact_size(Vec2::splat(picker_h), Sense::click_and_drag());
                    self.handle_sv_input(ui, sv_rect, &sv_resp, &mut capture_originals, &mut action);
                    self.paint_sv_square(ui, sv_rect);

                    // 6-segment Hue bar.
                    let (hue_rect, hue_resp) =
                        ui.allocate_exact_size(Vec2::new(22.0, picker_h), Sense::click_and_drag());
                    self.handle_hue_input(ui, hue_rect, &hue_resp, &mut capture_originals, &mut action);
                    self.paint_hue_bar(ui, hue_rect);

                    // Right column: swatch + R / G / B / Hex / Time.
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                        let sel_kp = self.keypoints[sel_idx];
                        let rgb = color3_to_u8(sel_kp.color);

                        // Selected stop swatch.
                        let sw_w = ui.available_width().max(if narrow { 96.0 } else { 120.0 });
                        let (sw_rect, _) = ui.allocate_exact_size(Vec2::new(sw_w, 28.0), Sense::hover());
                        let sp = ui.painter();
                        sp.rect_filled(sw_rect, CornerRadius::same(2), color3_to_c32(sel_kp.color));
                        sp.rect_stroke(sw_rect, CornerRadius::same(2), Stroke::new(1.0, BORDER_COLOR), StrokeKind::Inside);

                        // R / G / B row.
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = if narrow { 2.0 } else { 4.0 };
                            let channels = [
                                ("R", FieldId::R, 0usize, rgb[0]),
                                ("G", FieldId::G, 1usize, rgb[1]),
                                ("B", FieldId::B, 2usize, rgb[2]),
                            ];
                            for (label, fid, ch, val) in channels {
                                ui.label(egui::RichText::new(label).size(UI_FONT).color(prop_text()));
                                if let Some(v) = self.u8_field(ui, fid, val, ch_w) {
                                    let mut next = rgb;
                                    next[ch] = v;
                                    if self.set_selected_rgb(next) {
                                        action = EditorAction::CommitDiscrete(self.sequence());
                                    }
                                }
                            }
                        });

                        // Hex row.
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Hex").size(UI_FONT).color(prop_text()));
                            if let Some(parsed) = self.hex_field(ui, rgb, 96.0) {
                                if self.set_selected_rgb(parsed) {
                                    action = EditorAction::CommitDiscrete(self.sequence());
                                }
                            }
                        });

                        // Time row (disabled for endpoints).
                        let is_ep = self.is_endpoint(sel_idx);
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("Time").size(UI_FONT).color(prop_text()));
                            if let Some(t) = self.time_field(ui, sel_kp.time, 72.0, !is_ep) {
                                if self.set_stop_time(sel_idx, t) {
                                    action = EditorAction::CommitDiscrete(self.sequence());
                                }
                            }
                        });

                        let stop_info = format!("Stop {} / {}", sel_idx + 1, self.keypoints.len());
                        ui.label(egui::RichText::new(stop_info).size(11.0).color(DIM_TEXT));
                    });
                });

                // Finish any active drag when the primary mouse button is released.
                let primary_down = ui.input(|i| i.pointer.primary_down());
                if !primary_down && self.drag.is_some() {
                    if let Some(d) = self.drag.take() {
                        if d.changed {
                            action = EditorAction::CommitDrag {
                                originals: d.originals,
                                sequence: self.sequence(),
                            };
                        }
                    }
                }

                ui.separator();

                // Bottom bar: Delete (interior only), Reset (2-stop white), Close.
                let can_del = self.can_delete_selected();
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_clicked = true;
                        }
                        if ui.button("Reset").clicked() {
                            self.reset();
                            action = EditorAction::CommitDiscrete(self.sequence());
                        }
                        if ui.add_enabled(can_del, egui::Button::new("Delete")).clicked() && self.delete_selected() {
                            action = EditorAction::CommitDiscrete(self.sequence());
                        }
                    });
                });
            });

        // Keyboard shortcuts when no text field is focused: Delete removes selected
        // interior stop; Escape closes the window.
        if !had_edit_field
            && self.edit_field.is_none()
            && !ctx.egui_wants_keyboard_input()
            && frame_no > self.opened_frame
        {
            let (del, esc) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if del && self.drag.is_none() && self.delete_selected() {
                action = EditorAction::CommitDiscrete(self.sequence());
            } else if esc && self.drag.is_none() {
                close_clicked = true;
            }
        }

        if close_clicked {
            open = false;
        }

        // If closed while a drag was active, finalize its undo entry.
        if !open {
            if let Some(d) = self.drag.take() {
                if d.changed {
                    action = EditorAction::CommitDrag {
                        originals: d.originals,
                        sequence: self.sequence(),
                    };
                }
            }
        }

        EditorOutput { open, action }
    }

    fn time_to_x(&self, bar: Rect, t: f32) -> f32 {
        bar.min.x + t.clamp(0.0, 1.0) * bar.width()
    }

    fn x_to_time(&self, bar: Rect, x: f32) -> f32 {
        ((x - bar.min.x) / bar.width().max(1.0)).clamp(0.0, 1.0)
    }

    fn pin_center(&self, bar: Rect, idx: usize) -> Pos2 {
        let x = self.time_to_x(bar, self.keypoints[idx].time);
        Pos2::new(x, bar.max.y + 12.0)
    }

    fn hit_test_pin(&self, bar: Rect, pos: Pos2) -> Option<usize> {
        let (hit_x, hit_y) = if rustudio_core::rustudio_settings::mobile_ui() {
            (18.0, 18.0)
        } else {
            (PIN_HIT_RADIUS, 12.0)
        };
        let sel = self.selected.min(self.keypoints.len().saturating_sub(1));
        let mut best: Option<(usize, f32)> = None;
        for i in 0..self.keypoints.len() {
            let c = self.pin_center(bar, i);
            let dx = (pos.x - c.x).abs();
            let dy = (pos.y - c.y).abs();
            if dx <= hit_x && dy <= hit_y {
                let d = (pos - c).length();
                let replace = match best {
                    None => true,
                    Some((bi, bd)) => d < bd - 0.5 || ((d - bd).abs() <= 0.5 && i == sel && bi != sel),
                };
                if replace {
                    best = Some((i, d));
                }
            }
        }
        best.map(|(i, _)| i)
    }

    fn handle_gradient_input(
        &mut self,
        ui: &mut egui::Ui,
        track_rect: Rect,
        bar_rect: Rect,
        resp: &egui::Response,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
    ) {
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        let primary_down = ui.input(|i| i.pointer.primary_down());

        if primary_pressed && resp.is_pointer_button_down_on() && self.drag.is_none() {
            if let Some(pos) = pointer.filter(|p| track_rect.contains(*p)) {
                self.edit_field = None;
                if let Some(idx) = self.hit_test_pin(bar_rect, pos) {
                    self.select_stop(idx);
                    if !self.is_endpoint(idx) {
                        self.drag = Some(DragState {
                            kind: DragKind::Stop(idx),
                            originals: capture_originals(),
                            changed: false,
                        });
                    }
                } else if bar_rect.expand2(Vec2::new(BAR_PAD_X, 0.0)).contains(pos)
                    && self.keypoints.len() < MAX_KEYPOINTS
                {
                    let originals = capture_originals();
                    let t = self.x_to_time(bar_rect, pos.x);
                    if let Some(new_idx) = self.insert_stop(t) {
                        self.drag = Some(DragState {
                            kind: DragKind::Stop(new_idx),
                            originals,
                            changed: true,
                        });
                        *action = EditorAction::Live(self.sequence());
                    }
                }
            }
        }

        if primary_down {
            if let (Some(DragKind::Stop(idx)), Some(pos)) = (self.drag.as_ref().map(|d| d.kind), pointer) {
                let t = self.x_to_time(bar_rect, pos.x);
                if self.move_stop(idx, t) {
                    if let Some(d) = self.drag.as_mut() {
                        d.changed = true;
                    }
                    *action = EditorAction::Live(self.sequence());
                }
            }
        }

        if matches!(self.drag.as_ref().map(|d| d.kind), Some(DragKind::Stop(_))) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if let Some(hover) = resp.hover_pos() {
            if let Some(idx) = self.hit_test_pin(bar_rect, hover) {
                ui.ctx().set_cursor_icon(if self.is_endpoint(idx) {
                    CursorIcon::PointingHand
                } else {
                    CursorIcon::Grab
                });
            } else if bar_rect.contains(hover) && self.keypoints.len() < MAX_KEYPOINTS {
                ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
            }
        }
    }

    fn paint_gradient_and_pins(&self, ui: &egui::Ui, track_rect: Rect, bar_rect: Rect, hover: Option<Pos2>) {
        let painter = ui.painter_at(track_rect);

        // Smooth linear RGB gradient preview bar via egui::epaint::Mesh per stop pair.
        painter.rect_filled(bar_rect, CornerRadius::same(2), PANEL_BG);
        if self.keypoints.len() >= 2 {
            let mut mesh = egui::epaint::Mesh::default();
            for w in self.keypoints.windows(2) {
                let (a, b) = (&w[0], &w[1]);
                let x0 = self.time_to_x(bar_rect, a.time);
                let x1 = self.time_to_x(bar_rect, b.time);
                let ca = color3_to_c32(a.color);
                let cb = color3_to_c32(b.color);
                let base = mesh.vertices.len() as u32;
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: Pos2::new(x0, bar_rect.min.y),
                    uv: egui::epaint::WHITE_UV,
                    color: ca,
                });
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: Pos2::new(x1, bar_rect.min.y),
                    uv: egui::epaint::WHITE_UV,
                    color: cb,
                });
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: Pos2::new(x1, bar_rect.max.y),
                    uv: egui::epaint::WHITE_UV,
                    color: cb,
                });
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: Pos2::new(x0, bar_rect.max.y),
                    uv: egui::epaint::WHITE_UV,
                    color: ca,
                });
                mesh.add_triangle(base, base + 1, base + 2);
                mesh.add_triangle(base, base + 2, base + 3);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        painter.rect_stroke(bar_rect, CornerRadius::same(2), Stroke::new(1.0, BORDER_COLOR), StrokeKind::Inside);

        // Pin handles underneath the bar (selected drawn last so it stays on top).
        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let hovered_pin = hover.and_then(|h| self.hit_test_pin(bar_rect, h));
        for pass in [false, true] {
            for (i, kp) in self.keypoints.iter().enumerate() {
                let is_sel = i == sel_idx;
                if is_sel != pass {
                    continue;
                }
                let x = self.time_to_x(bar_rect, kp.time);
                let tip_y = bar_rect.max.y + 1.0;
                let fill = color3_to_c32(kp.color);
                let outline = if is_sel {
                    SELECTED_ACCENT
                } else if hovered_pin == Some(i) {
                    Color32::WHITE
                } else {
                    PIN_BORDER
                };
                let tri = vec![
                    Pos2::new(x, tip_y),
                    Pos2::new(x - 5.5, tip_y + 6.0),
                    Pos2::new(x + 5.5, tip_y + 6.0),
                ];
                painter.add(egui::Shape::convex_polygon(tri, outline, Stroke::NONE));

                let body = Rect::from_min_size(Pos2::new(x - 6.0, tip_y + 6.0), Vec2::new(12.0, 12.0));
                painter.rect_filled(body, CornerRadius::same(2), fill);
                let stroke_w = if is_sel { 2.0 } else { 1.2 };
                painter.rect_stroke(body, CornerRadius::same(2), Stroke::new(stroke_w, outline), StrokeKind::Outside);
            }
        }
    }

    fn handle_sv_input(
        &mut self,
        ui: &mut egui::Ui,
        sv_rect: Rect,
        resp: &egui::Response,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
    ) {
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        let primary_down = ui.input(|i| i.pointer.primary_down());

        if primary_pressed && resp.is_pointer_button_down_on() && self.drag.is_none() {
            if let Some(pos) = pointer.filter(|p| sv_rect.contains(*p)) {
                self.edit_field = None;
                let originals = capture_originals();
                let s = ((pos.x - sv_rect.min.x) / sv_rect.width().max(1.0)).clamp(0.0, 1.0);
                let v = (1.0 - (pos.y - sv_rect.min.y) / sv_rect.height().max(1.0)).clamp(0.0, 1.0);
                let changed = self.set_selected_hsv(self.hsv.0, s, v);
                self.drag = Some(DragState {
                    kind: DragKind::SvSquare,
                    originals,
                    changed,
                });
                if changed {
                    *action = EditorAction::Live(self.sequence());
                }
            }
        }

        if primary_down && matches!(self.drag.as_ref().map(|d| d.kind), Some(DragKind::SvSquare)) {
            if let Some(pos) = pointer {
                let s = ((pos.x - sv_rect.min.x) / sv_rect.width().max(1.0)).clamp(0.0, 1.0);
                let v = (1.0 - (pos.y - sv_rect.min.y) / sv_rect.height().max(1.0)).clamp(0.0, 1.0);
                if self.set_selected_hsv(self.hsv.0, s, v) {
                    if let Some(d) = self.drag.as_mut() {
                        d.changed = true;
                    }
                    *action = EditorAction::Live(self.sequence());
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }
    }

    fn paint_sv_square(&self, ui: &egui::Ui, sv_rect: Rect) {
        let painter = ui.painter_at(sv_rect);
        let mut mesh = egui::epaint::Mesh::default();
        let hue = self.hsv.0;
        let stride = (SV_GRID_STEPS + 1) as u32;
        for gy in 0..=SV_GRID_STEPS {
            let v = 1.0 - gy as f32 / SV_GRID_STEPS as f32;
            let y = sv_rect.min.y + (gy as f32 / SV_GRID_STEPS as f32) * sv_rect.height();
            for gx in 0..=SV_GRID_STEPS {
                let s = gx as f32 / SV_GRID_STEPS as f32;
                let x = sv_rect.min.x + (gx as f32 / SV_GRID_STEPS as f32) * sv_rect.width();
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: Pos2::new(x, y),
                    uv: egui::epaint::WHITE_UV,
                    color: color3_to_c32(hsv_to_color3(hue, s, v)),
                });
            }
        }
        for gy in 0..SV_GRID_STEPS as u32 {
            for gx in 0..SV_GRID_STEPS as u32 {
                let v00 = gy * stride + gx;
                let v10 = v00 + 1;
                let v01 = (gy + 1) * stride + gx;
                let v11 = v01 + 1;
                mesh.add_triangle(v00, v10, v11);
                mesh.add_triangle(v00, v11, v01);
            }
        }
        painter.add(egui::Shape::mesh(mesh));
        painter.rect_stroke(sv_rect, CornerRadius::ZERO, Stroke::new(1.0, BORDER_COLOR), StrokeKind::Inside);

        // Selection cursor circle.
        let cx = sv_rect.min.x + self.hsv.1.clamp(0.0, 1.0) * sv_rect.width();
        let cy = sv_rect.min.y + (1.0 - self.hsv.2.clamp(0.0, 1.0)) * sv_rect.height();
        let center = Pos2::new(cx, cy);
        painter.circle_stroke(center, 5.5, Stroke::new(1.5, Color32::BLACK));
        painter.circle_stroke(center, 4.2, Stroke::new(1.5, Color32::WHITE));
    }

    fn handle_hue_input(
        &mut self,
        ui: &mut egui::Ui,
        hue_rect: Rect,
        resp: &egui::Response,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
    ) {
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        let primary_down = ui.input(|i| i.pointer.primary_down());

        if primary_pressed && resp.is_pointer_button_down_on() && self.drag.is_none() {
            if let Some(pos) = pointer.filter(|p| hue_rect.contains(*p)) {
                self.edit_field = None;
                let originals = capture_originals();
                let frac = ((pos.y - hue_rect.min.y) / hue_rect.height().max(1.0)).clamp(0.0, 1.0);
                let h = (frac * 360.0).min(359.999);
                let changed = self.set_selected_hsv(h, self.hsv.1, self.hsv.2);
                self.drag = Some(DragState {
                    kind: DragKind::HueBar,
                    originals,
                    changed,
                });
                if changed {
                    *action = EditorAction::Live(self.sequence());
                }
            }
        }

        if primary_down && matches!(self.drag.as_ref().map(|d| d.kind), Some(DragKind::HueBar)) {
            if let Some(pos) = pointer {
                let frac = ((pos.y - hue_rect.min.y) / hue_rect.height().max(1.0)).clamp(0.0, 1.0);
                let h = (frac * 360.0).min(359.999);
                if self.set_selected_hsv(h, self.hsv.1, self.hsv.2) {
                    if let Some(d) = self.drag.as_mut() {
                        d.changed = true;
                    }
                    *action = EditorAction::Live(self.sequence());
                }
            }
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        } else if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
    }

    fn paint_hue_bar(&self, ui: &egui::Ui, hue_rect: Rect) {
        let painter = ui.painter_at(hue_rect);
        const HUE_STOPS: [Color32; 7] = [
            Color32::from_rgb(255, 0, 0),
            Color32::from_rgb(255, 255, 0),
            Color32::from_rgb(0, 255, 0),
            Color32::from_rgb(0, 255, 255),
            Color32::from_rgb(0, 0, 255),
            Color32::from_rgb(255, 0, 255),
            Color32::from_rgb(255, 0, 0),
        ];
        let mut mesh = egui::epaint::Mesh::default();
        for (i, &c) in HUE_STOPS.iter().enumerate() {
            let y = hue_rect.min.y + (i as f32 / 6.0) * hue_rect.height();
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(hue_rect.min.x, y),
                uv: egui::epaint::WHITE_UV,
                color: c,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(hue_rect.max.x, y),
                uv: egui::epaint::WHITE_UV,
                color: c,
            });
        }
        for seg in 0..6u32 {
            let base = seg * 2;
            mesh.add_triangle(base, base + 1, base + 3);
            mesh.add_triangle(base, base + 3, base + 2);
        }
        painter.add(egui::Shape::mesh(mesh));
        painter.rect_stroke(hue_rect, CornerRadius::ZERO, Stroke::new(1.0, BORDER_COLOR), StrokeKind::Inside);

        let y = hue_rect.min.y + (self.hsv.0.rem_euclid(360.0) / 360.0) * hue_rect.height();
        let indicator = Rect::from_min_max(
            Pos2::new(hue_rect.min.x + 1.0, (y - 2.0).max(hue_rect.min.y)),
            Pos2::new(hue_rect.max.x - 1.0, (y + 2.0).min(hue_rect.max.y)),
        );
        painter.rect_stroke(indicator, CornerRadius::ZERO, Stroke::new(1.5, Color32::BLACK), StrokeKind::Outside);
        painter.rect_stroke(indicator, CornerRadius::ZERO, Stroke::new(1.2, Color32::WHITE), StrokeKind::Inside);
    }

    fn u8_field(&mut self, ui: &mut egui::Ui, id: FieldId, value: u8, width: f32) -> Option<u8> {
        let mut text = match &self.edit_field {
            Some((fid, s)) if *fid == id => s.clone(),
            _ => value.to_string(),
        };
        let resp = ui.add(
            egui::TextEdit::singleline(&mut text)
                .id(egui::Id::new(("cseq_field", id as u8)))
                .desired_width(width)
                .font(FontId::proportional(UI_FONT)),
        );
        let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if resp.lost_focus() {
            if matches!(self.edit_field, Some((fid, _)) if fid == id) {
                self.edit_field = None;
            }
            if esc {
                return None;
            }
            return text.trim().parse::<i32>().ok().map(|v| v.clamp(0, 255) as u8);
        }
        if resp.has_focus() {
            if esc {
                self.edit_field = None;
                resp.surrender_focus();
                return None;
            }
            if enter {
                self.edit_field = None;
                resp.surrender_focus();
                return text.trim().parse::<i32>().ok().map(|v| v.clamp(0, 255) as u8);
            }
            self.edit_field = Some((id, text));
            return None;
        }
        None
    }

    fn hex_field(&mut self, ui: &mut egui::Ui, rgb: [u8; 3], width: f32) -> Option<[u8; 3]> {
        let id = FieldId::Hex;
        let mut text = match &self.edit_field {
            Some((fid, s)) if *fid == id => s.clone(),
            _ => format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]),
        };
        let resp = ui.add(
            egui::TextEdit::singleline(&mut text)
                .id(egui::Id::new(("cseq_field", id as u8)))
                .desired_width(width)
                .font(FontId::proportional(UI_FONT)),
        );
        let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if resp.lost_focus() {
            if matches!(self.edit_field, Some((fid, _)) if fid == id) {
                self.edit_field = None;
            }
            if esc {
                return None;
            }
            return parse_hex(&text);
        }
        if resp.has_focus() {
            if esc {
                self.edit_field = None;
                resp.surrender_focus();
                return None;
            }
            if enter {
                self.edit_field = None;
                resp.surrender_focus();
                return parse_hex(&text);
            }
            self.edit_field = Some((id, text));
            return None;
        }
        None
    }

    fn time_field(&mut self, ui: &mut egui::Ui, value: f32, width: f32, enabled: bool) -> Option<f32> {
        let id = FieldId::Time;
        let mut text = match &self.edit_field {
            Some((fid, s)) if *fid == id && enabled => s.clone(),
            _ => fmt_num(value as f64),
        };
        let resp = ui.add_enabled(
            enabled,
            egui::TextEdit::singleline(&mut text)
                .id(egui::Id::new(("cseq_field", id as u8)))
                .desired_width(width)
                .font(FontId::proportional(UI_FONT)),
        );
        if !enabled {
            if matches!(self.edit_field, Some((fid, _)) if fid == id) {
                self.edit_field = None;
            }
            return None;
        }
        let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
        if resp.lost_focus() {
            if matches!(self.edit_field, Some((fid, _)) if fid == id) {
                self.edit_field = None;
            }
            if esc {
                return None;
            }
            return text.trim().parse::<f32>().ok().filter(|v| v.is_finite());
        }
        if resp.has_focus() {
            if esc {
                self.edit_field = None;
                resp.surrender_focus();
                return None;
            }
            if enter {
                self.edit_field = None;
                resp.surrender_focus();
                return text.trim().parse::<f32>().ok().filter(|v| v.is_finite());
            }
            self.edit_field = Some((id, text));
            return None;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kp(t: f32, r: f32, g: f32, b: f32) -> ColorSequenceKeypoint {
        ColorSequenceKeypoint::new(t, Color3::new(r, g, b))
    }

    fn make_editor(kps: Vec<ColorSequenceKeypoint>) -> ColorSequenceEditor {
        ColorSequenceEditor::new(
            vec![Ref::new()],
            "UIGradient".to_string(),
            "Grad".to_string(),
            "Color".to_string(),
            &ColorSequence { keypoints: kps },
            0,
            1,
        )
    }

    #[test]
    fn insert_interpolated_stop_sorting_and_cap() {
        let mut ed = make_editor(vec![kp(0.0, 1.0, 0.0, 0.0), kp(1.0, 0.0, 0.0, 1.0)]);
        assert_eq!(ed.title, "UIGradient \"Grad\" Color");
        assert_eq!(ed.keypoints.len(), 2);

        // Inserting at t=0.5 linearly interpolates red -> blue to (0.5, 0.0, 0.5).
        let mid = ed.insert_stop(0.5).unwrap();
        assert_eq!(mid, 1);
        assert_eq!(ed.selected, 1);
        assert!((ed.keypoints[1].color.r - 0.5).abs() < 1e-5);
        assert!(ed.keypoints[1].color.g.abs() < 1e-5);
        assert!((ed.keypoints[1].color.b - 0.5).abs() < 1e-5);

        // Out-of-order insertion maintains ascending time order.
        let early = ed.insert_stop(0.25).unwrap();
        assert_eq!(early, 1);
        assert_eq!(ed.selected, 1);
        let times: Vec<f32> = ed.keypoints.iter().map(|k| k.time).collect();
        assert_eq!(times, vec![0.0, 0.25, 0.5, 1.0]);

        // Fill up to MAX_KEYPOINTS (20), then verify 21st is rejected.
        for n in 0..16 {
            let t = 0.05 + n as f32 * 0.05;
            assert!(ed.insert_stop(t).is_some());
        }
        assert_eq!(ed.keypoints.len(), MAX_KEYPOINTS);
        assert!(ed.insert_stop(0.42).is_none());

        let seq = ed.sequence();
        assert_eq!(seq.keypoints.len(), MAX_KEYPOINTS);
        assert_eq!(seq.keypoints.first().unwrap().time, 0.0);
        assert_eq!(seq.keypoints.last().unwrap().time, 1.0);
        for w in seq.keypoints.windows(2) {
            assert!(w[0].time <= w[1].time);
        }
    }

    #[test]
    fn move_stop_locks_endpoints_and_clamps_by_min_stop_gap() {
        let mut ed = make_editor(vec![
            kp(0.0, 1.0, 0.0, 0.0),
            kp(0.3, 0.0, 1.0, 0.0),
            kp(0.7, 0.0, 0.0, 1.0),
            kp(1.0, 1.0, 1.0, 1.0),
        ]);

        // Endpoints stay locked at 0.0 and 1.0.
        assert!(!ed.move_stop(0, 0.4));
        assert_eq!(ed.keypoints[0].time, 0.0);
        let last = ed.keypoints.len() - 1;
        assert!(!ed.move_stop(last, 0.6));
        assert_eq!(ed.keypoints[last].time, 1.0);
        assert!(!ed.set_stop_time(0, 0.2));
        assert!(!ed.set_stop_time(last, 0.8));

        // Moving stop 1 past neighbor stop 2 clamps to 0.7 - MIN_STOP_GAP.
        assert!(ed.move_stop(1, 0.95));
        assert!((ed.keypoints[1].time - (0.7 - MIN_STOP_GAP)).abs() < 1e-6);

        // Moving stop 1 before endpoint 0 clamps to 0.0 + MIN_STOP_GAP.
        assert!(ed.move_stop(1, -0.5));
        assert!((ed.keypoints[1].time - MIN_STOP_GAP).abs() < 1e-6);

        // Text-field time edit re-sorts and tracks selection.
        ed.select_stop(2);
        assert!(ed.set_stop_time(2, 0.0001)); // clamped to MIN_STOP_GAP
        assert!((ed.keypoints[ed.selected].time - MIN_STOP_GAP).abs() < 1e-6);
        assert!(ed.set_stop_time(ed.selected, 0.5));
        assert_eq!(ed.selected, 2);
        assert!((ed.keypoints[2].time - 0.5).abs() < 1e-6);
    }

    #[test]
    fn delete_protects_endpoints_and_reset_restores_two_stop_white() {
        let mut ed = make_editor(vec![
            kp(0.0, 1.0, 0.0, 0.0),
            kp(0.5, 0.0, 1.0, 0.0),
            kp(1.0, 0.0, 0.0, 1.0),
        ]);

        ed.select_stop(0);
        assert!(!ed.can_delete_selected());
        assert!(!ed.delete_selected());

        ed.select_stop(2);
        assert!(!ed.can_delete_selected());
        assert!(!ed.delete_selected());

        ed.select_stop(1);
        assert!(ed.can_delete_selected());
        assert!(ed.delete_selected());
        assert_eq!(ed.keypoints.len(), 2);
        assert!(!ed.can_delete_selected());

        // Reset restores 2-stop white sequence.
        ed.reset();
        let seq = ed.sequence();
        assert_eq!(seq.keypoints.len(), 2);
        assert_eq!(seq.keypoints[0].time, 0.0);
        assert_eq!(seq.keypoints[1].time, 1.0);
        assert_eq!(seq.keypoints[0].color, Color3::new(1.0, 1.0, 1.0));
        assert_eq!(seq.keypoints[1].color, Color3::new(1.0, 1.0, 1.0));
        assert_eq!(ed.selected, 0);
    }

    #[test]
    fn normalize_and_build_sorted_color_sequence_keypoints() {
        // Unsorted and out-of-range keypoints normalize cleanly.
        let raw = ColorSequence {
            keypoints: vec![
                kp(0.8, 0.0, 0.0, 1.0),
                kp(0.2, 1.0, 0.0, 0.0),
                kp(0.5, 0.0, 1.0, 0.0),
            ],
        };
        let ed = ColorSequenceEditor::new(
            vec![Ref::new()],
            "ParticleEmitter".into(),
            "Spark".into(),
            "Color".into(),
            &raw,
            0,
            1,
        );
        let seq = ed.sequence();
        assert_eq!(seq.keypoints.len(), 3);
        assert_eq!(seq.keypoints[0].time, 0.0);
        assert_eq!(seq.keypoints[0].color, Color3::new(1.0, 0.0, 0.0));
        assert_eq!(seq.keypoints[1].time, 0.5);
        assert_eq!(seq.keypoints[2].time, 1.0);
        assert_eq!(seq.keypoints[2].color, Color3::new(0.0, 0.0, 1.0));
    }

    #[test]
    fn headless_ui_renders_cleanly() {
        let mut ed = make_editor(vec![kp(0.0, 1.0, 0.2, 0.1), kp(1.0, 0.1, 0.4, 1.0)]);
        let ctx = egui::Context::default();
        let mut out_open = false;
        ctx.run_ui(egui::RawInput::default(), |_| {
            let out = ed.ui(&ctx, 2, Vec::new);
            out_open = out.open;
            assert!(matches!(out.action, EditorAction::None));
        })
        .textures_delta
        .clear();
        assert!(out_open);
    }
}
