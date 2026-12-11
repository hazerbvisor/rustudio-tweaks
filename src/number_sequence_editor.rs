//! Roblox Studio-style floating `NumberSequence` curve editor.
//!
//! Opens from the `...` button on any `Variant::NumberSequence` property in the
//! Properties panel (e.g. `ParticleEmitter.Size`, `ParticleEmitter.Squash`,
//! `ParticleEmitter.Transparency`, `Beam.Transparency`, `Trail.Transparency`,
//! `Trail.WidthScale`, `UIGradient.Transparency`).
//!
//! Features:
//! - Draggable floating window titled `<ClassName> "<Name>" <PropertyName>`.
//! - Per-property `NumberSequenceBounds` (hard clamps + default Y range +
//!   auto-expansion to fit existing keypoints and envelopes).
//! - Top-left / bottom-left Y-axis max/min range inputs.
//! - Interactive 2D curve graph (10x4 dotted grid, Time `0..1` on X, Value on
//!   Y) with shaded envelope band, piecewise-linear curve, draggable keypoint
//!   nodes (endpoints locked in X, interior clamped between neighbors), and
//!   vertical envelope handles on the selected keypoint with a minimum grab
//!   offset when `envelope == 0`.
//! - Click empty graph / curve to insert keypoints (up to Roblox's 20-keypoint
//!   cap, kept sorted by time).
//! - Bottom bar with `Time`, `Value`, `Envelope`, `Delete`, `Reset`, `Close`.

use egui::{Color32, CornerRadius, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use rbx_dom_weak::types::{NumberSequence, NumberSequenceKeypoint, Ref, Variant};
use rustudio_engine::theme;

use crate::properties::fmt_num;

/// Maximum keypoints allowed by Roblox for a `NumberSequence`.
pub const MAX_KEYPOINTS: usize = 20;

/// Minimum visual/grab offset (in points) for envelope handles when `envelope == 0`.
const MIN_ENV_HANDLE_PX: f32 = 14.0;

const GRAPH_GRID_COLS: usize = 10;
const GRAPH_GRID_ROWS: usize = 4;
const HIT_RADIUS: f32 = 10.0;
const GRAPH_PAD: Vec2 = Vec2::new(12.0, 16.0);
const UI_FONT: f32 = 12.0;

struct Palette {
    win_bg: Color32,
    border: Color32,
    divider: Color32,
    graph_bg: Color32,
    graph_border: Color32,
    grid_minor: Color32,
    grid_major: Color32,
    zero_line: Color32,
    curve: Color32,
    env_fill: Color32,
    env_stroke: Color32,
    env_handle: Color32,
    env_handle_hot: Color32,
    node_fill: Color32,
    node_hover: Color32,
    node_stroke: Color32,
    node_selected: Color32,
    node_selected_ring: Color32,
    text: Color32,
    text_dim: Color32,
    input_bg: Color32,
    input_disabled_bg: Color32,
    btn_bg: Color32,
    btn_hover: Color32,
    accent: Color32,
    accent_fg: Color32,
    danger: Color32,
    badge_bg: Color32,
}

impl Palette {
    fn current() -> Self {
        let dark = theme::is_dark();
        let accent = theme::accent();
        if dark {
            Self {
                win_bg: theme::panel(),
                border: theme::divider(),
                divider: theme::divider(),
                graph_bg: Color32::from_rgb(28, 29, 33),
                graph_border: Color32::from_rgb(64, 67, 76),
                grid_minor: Color32::from_rgb(41, 43, 50),
                grid_major: Color32::from_rgb(54, 57, 66),
                zero_line: Color32::from_rgb(92, 97, 112),
                curve: Color32::from_rgb(236, 238, 244),
                env_fill: Color32::from_rgba_unmultiplied(220, 74, 74, 48),
                env_stroke: Color32::from_rgba_unmultiplied(224, 92, 92, 185),
                env_handle: Color32::from_rgb(228, 86, 86),
                env_handle_hot: Color32::from_rgb(255, 126, 126),
                node_fill: Color32::from_rgb(42, 45, 54),
                node_hover: Color32::from_rgb(78, 86, 104),
                node_stroke: Color32::from_rgb(220, 224, 234),
                node_selected: accent,
                node_selected_ring: Color32::WHITE,
                text: theme::text(),
                text_dim: theme::text_dim(),
                input_bg: Color32::from_rgb(24, 25, 29),
                input_disabled_bg: Color32::from_rgb(33, 35, 40),
                btn_bg: theme::panel_alt(),
                btn_hover: theme::hover_bg(),
                accent,
                accent_fg: theme::text_on(accent),
                danger: Color32::from_rgb(220, 74, 74),
                badge_bg: Color32::from_rgba_unmultiplied(20, 22, 27, 224),
            }
        } else {
            Self {
                win_bg: theme::panel(),
                border: theme::divider(),
                divider: theme::divider(),
                graph_bg: Color32::from_rgb(250, 251, 253),
                graph_border: Color32::from_rgb(190, 195, 206),
                grid_minor: Color32::from_rgb(234, 237, 242),
                grid_major: Color32::from_rgb(214, 219, 228),
                zero_line: Color32::from_rgb(150, 156, 170),
                curve: Color32::from_rgb(42, 46, 56),
                env_fill: Color32::from_rgba_unmultiplied(215, 62, 62, 38),
                env_stroke: Color32::from_rgba_unmultiplied(205, 62, 62, 165),
                env_handle: Color32::from_rgb(214, 66, 66),
                env_handle_hot: Color32::from_rgb(238, 92, 92),
                node_fill: Color32::WHITE,
                node_hover: Color32::from_rgb(226, 234, 248),
                node_stroke: Color32::from_rgb(56, 62, 74),
                node_selected: accent,
                node_selected_ring: Color32::WHITE,
                text: theme::text(),
                text_dim: theme::text_dim(),
                input_bg: Color32::WHITE,
                input_disabled_bg: Color32::from_rgb(236, 238, 242),
                btn_bg: theme::panel_alt(),
                btn_hover: theme::hover_bg(),
                accent,
                accent_fg: theme::text_on(accent),
                danger: Color32::from_rgb(206, 58, 58),
                badge_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 232),
            }
        }
    }
}

/// Value bounds and default Y-axis range for a `NumberSequence` property.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberSequenceBounds {
    pub hard_min: Option<f32>,
    pub hard_max: Option<f32>,
    pub default_min: f32,
    pub default_max: f32,
}

impl NumberSequenceBounds {
    /// Returns Studio's bounds and default Y range for `(class, prop)`.
    pub fn for_property(class: &str, prop: &str) -> Self {
        match (class, prop) {
            (_, "Transparency") => Self {
                hard_min: Some(0.0),
                hard_max: Some(1.0),
                default_min: 0.0,
                default_max: 1.0,
            },
            ("ParticleEmitter" | "ParticleEmitter2D", "Size") => Self {
                hard_min: Some(0.0),
                hard_max: None,
                default_min: 0.0,
                default_max: 10.0,
            },
            ("ParticleEmitter" | "ParticleEmitter2D", "Squash") => Self {
                hard_min: None,
                hard_max: None,
                default_min: -3.0,
                default_max: 3.0,
            },
            ("Trail", "WidthScale") => Self {
                hard_min: Some(0.0),
                hard_max: None,
                default_min: 0.0,
                default_max: 1.0,
            },
            _ => Self {
                hard_min: None,
                hard_max: None,
                default_min: 0.0,
                default_max: 1.0,
            },
        }
    }

    /// Clamps a keypoint value to this property's hard bounds.
    pub fn clamp_value(&self, v: f32) -> f32 {
        let mut v = if v.is_finite() { v } else { self.default_min };
        if let Some(lo) = self.hard_min {
            v = v.max(lo);
        }
        if let Some(hi) = self.hard_max {
            v = v.min(hi);
        }
        v
    }

    /// Clamps a keypoint envelope to be non-negative and fit hard bounds when
    /// both hard bounds are set (e.g. `Transparency` `0..=1`).
    pub fn clamp_envelope(&self, value: f32, env: f32) -> f32 {
        let mut e = if env.is_finite() { env.max(0.0) } else { 0.0 };
        if let (Some(lo), Some(hi)) = (self.hard_min, self.hard_max) {
            let v = self.clamp_value(value);
            let max_env = (v - lo).max(hi - v).max(0.0);
            e = e.min(max_env);
        }
        e
    }

    /// Computes a visible `[y_min, y_max]` range starting from defaults and
    /// expanding to fit every keypoint's `value ± envelope` (respecting hard bounds).
    pub fn fit_range(&self, keypoints: &[NumberSequenceKeypoint]) -> (f32, f32) {
        let mut lo = self.default_min;
        let mut hi = self.default_max;
        for kp in keypoints {
            let k_lo = self.clamp_value(kp.value - kp.envelope.max(0.0));
            let k_hi = self.clamp_value(kp.value + kp.envelope.max(0.0));
            lo = lo.min(k_lo);
            hi = hi.max(k_hi);
        }
        if let Some(hmin) = self.hard_min {
            lo = lo.max(hmin);
        }
        if let Some(hmax) = self.hard_max {
            hi = hi.min(hmax);
        }
        if hi - lo < 1e-4 {
            hi = lo + 1.0;
            if let Some(hmax) = self.hard_max {
                hi = hi.min(hmax);
            }
        }
        (lo, hi)
    }

    /// Clamps a `NumberSequence`'s keypoints to valid times, values, envelopes,
    /// sorted order, endpoints at `0.0` and `1.0`, and at most `MAX_KEYPOINTS`.
    pub fn normalize(&self, seq: &NumberSequence) -> Vec<NumberSequenceKeypoint> {
        let mut kps: Vec<NumberSequenceKeypoint> = seq
            .keypoints
            .iter()
            .map(|k| {
                let t = if k.time.is_finite() { k.time.clamp(0.0, 1.0) } else { 0.0 };
                let v = self.clamp_value(k.value);
                let e = self.clamp_envelope(v, k.envelope);
                NumberSequenceKeypoint::new(t, v, e)
            })
            .collect();

        if kps.is_empty() {
            let v = self.clamp_value(0.0);
            return vec![
                NumberSequenceKeypoint::new(0.0, v, 0.0),
                NumberSequenceKeypoint::new(1.0, v, 0.0),
            ];
        }
        if kps.len() == 1 {
            let k = kps[0];
            return vec![
                NumberSequenceKeypoint::new(0.0, k.value, k.envelope),
                NumberSequenceKeypoint::new(1.0, k.value, k.envelope),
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldId {
    YMax,
    YMin,
    Time,
    Value,
    Envelope,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DragKind {
    Keypoint(usize),
    EnvelopeTop { idx: usize, y_offset: f32 },
    EnvelopeBottom { idx: usize, y_offset: f32 },
    /// Mobile "Env" drag mode: vertical drag anywhere on the graph adjusts
    /// the selected keypoint's envelope smoothly.
    EnvelopeScrub { idx: usize, start_y: f32, start_env: f32 },
}

struct DragState {
    kind: DragKind,
    originals: Vec<(Ref, Option<Variant>)>,
    changed: bool,
}

/// Property-mutation intent emitted by `NumberSequenceEditor::ui` each frame.
#[derive(Clone, Debug)]
pub enum EditorAction {
    None,
    /// Live update while dragging a keypoint or envelope handle.
    Live(NumberSequence),
    /// End of a drag: commit as a single Undo step from `originals`.
    CommitDrag {
        originals: Vec<(Ref, Option<Variant>)>,
        sequence: NumberSequence,
    },
    /// Discrete edit (Delete, Reset, or committed numeric text input).
    CommitDiscrete(NumberSequence),
}

/// Output of drawing one frame of `NumberSequenceEditor`.
pub struct EditorOutput {
    pub open: bool,
    pub action: EditorAction,
}

/// Floating draggable Roblox Studio-style `NumberSequence` editor state.
pub struct NumberSequenceEditor {
    /// Target instances edited by this window (all selected instances having `prop`).
    pub targets: Vec<Ref>,
    /// Primary target's Roblox class name.
    pub class_name: String,
    /// Primary target's display name.
    pub instance_name: String,
    /// Property name (e.g. `"Transparency"`, `"Size"`, `"Squash"`, `"WidthScale"`).
    pub prop: String,
    /// Window title: `<ClassName> "<Name>" <PropertyName>`.
    pub title: String,
    /// Per-property bounds and default range.
    pub bounds: NumberSequenceBounds,
    /// Class default sequence restored by the `Reset` button.
    pub default_seq: NumberSequence,
    /// Current editable keypoints (`2..=20`, sorted by time, endpoints at `0.0` and `1.0`).
    pub keypoints: Vec<NumberSequenceKeypoint>,
    /// Index of the currently selected keypoint.
    pub selected: usize,
    /// Current visible Y-axis range.
    pub y_min: f32,
    pub y_max: f32,
    /// Active graph drag, if any.
    drag: Option<DragState>,
    /// Originals captured while a mobile precision slider is actively dragged.
    slider_drag: Option<(Vec<(Ref, Option<Variant>)>, bool)>,
    /// Mobile drag mode: false = move/add keypoints, true = vertical drag adjusts envelope.
    mobile_env_mode: bool,
    /// Active text edit field buffer.
    edit_field: Option<(FieldId, String)>,
    /// Last observed `doc.journal_end()`, for external Undo/Redo sync.
    pub last_journal: u64,
    /// Frame when this editor was opened.
    pub opened_frame: u64,
}

impl NumberSequenceEditor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        targets: Vec<Ref>,
        class_name: String,
        instance_name: String,
        prop: String,
        current: &NumberSequence,
        default_seq: NumberSequence,
        journal_end: u64,
        opened_frame: u64,
    ) -> Self {
        let bounds = NumberSequenceBounds::for_property(&class_name, &prop);
        let keypoints = bounds.normalize(current);
        let (y_min, y_max) = bounds.fit_range(&keypoints);
        let title = format!("{class_name} \"{instance_name}\" {prop}");
        Self {
            targets,
            class_name,
            instance_name,
            prop,
            title,
            bounds,
            default_seq,
            keypoints,
            selected: 0,
            y_min,
            y_max,
            drag: None,
            slider_drag: None,
            mobile_env_mode: false,
            edit_field: None,
            last_journal: journal_end,
            opened_frame,
        }
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some() || self.slider_drag.is_some()
    }

    pub fn set_instance_name(&mut self, name: String) {
        self.instance_name = name;
        self.title = format!("{} \"{}\" {}", self.class_name, self.instance_name, self.prop);
    }

    /// Synchronizes editor state from an external document change (e.g. Undo/Redo
    /// or inline text edit in the Properties panel).
    pub fn sync_from_external(&mut self, seq: &NumberSequence) {
        self.keypoints = self.bounds.normalize(seq);
        self.selected = self.selected.min(self.keypoints.len().saturating_sub(1));
        self.edit_field = None;
        self.expand_y_to_fit_keypoints();
    }

    /// Returns the current `NumberSequence`.
    pub fn sequence(&self) -> NumberSequence {
        NumberSequence {
            keypoints: self.keypoints.clone(),
        }
    }

    /// Returns true if `idx` is the first (`time == 0`) or last (`time == 1`) endpoint.
    pub fn is_endpoint(&self, idx: usize) -> bool {
        idx == 0 || idx + 1 >= self.keypoints.len()
    }

    /// Whether the currently selected keypoint can be deleted.
    pub fn can_delete_selected(&self) -> bool {
        self.keypoints.len() > 2 && !self.is_endpoint(self.selected)
    }

    /// Inserts a new keypoint at `(time, value)` (clamped to interior time and
    /// property bounds), maintaining sorted order and the 20-keypoint cap.
    /// Returns the inserted keypoint's index if inserted.
    pub fn insert_keypoint(&mut self, time: f32, value: f32) -> Option<usize> {
        if self.keypoints.len() >= MAX_KEYPOINTS {
            return None;
        }
        let t = if time.is_finite() { time.clamp(1e-4, 1.0 - 1e-4) } else { 0.5 };
        let v = self.bounds.clamp_value(value);
        let kp = NumberSequenceKeypoint::new(t, v, 0.0);
        // Always insert strictly between endpoints (index 0 at t=0 and last at t=1).
        let last = self.keypoints.len() - 1;
        let idx = self.keypoints[1..last]
            .iter()
            .position(|k| k.time > t)
            .map(|p| p + 1)
            .unwrap_or(last);
        self.keypoints.insert(idx, kp);
        self.selected = idx;
        self.edit_field = None;
        Some(idx)
    }

    /// Moves keypoint `idx` during a drag. Endpoints (`0` and `last`) stay
    /// locked at `time = 0.0` and `1.0`; interior keypoints are clamped between
    /// their neighbors' times.
    pub fn move_keypoint(&mut self, idx: usize, time: f32, value: f32) -> bool {
        if idx >= self.keypoints.len() {
            return false;
        }
        let old = self.keypoints[idx];
        let new_time = if idx == 0 {
            0.0
        } else if idx + 1 == self.keypoints.len() {
            1.0
        } else {
            let lo = self.keypoints[idx - 1].time;
            let hi = self.keypoints[idx + 1].time;
            if time.is_finite() {
                time.clamp(lo, hi)
            } else {
                old.time
            }
        };
        let new_value = self.bounds.clamp_value(value);
        let new_env = self.bounds.clamp_envelope(new_value, old.envelope);
        let changed = (new_time - old.time).abs() > 1e-6
            || (new_value - old.value).abs() > 1e-6
            || (new_env - old.envelope).abs() > 1e-6;
        if changed {
            self.keypoints[idx] = NumberSequenceKeypoint::new(new_time, new_value, new_env);
        }
        changed
    }

    /// Sets keypoint `idx`'s time (from the `Time` text field). Disabled for
    /// endpoints. Re-sorts interior keypoints if needed and updates `selected`.
    pub fn set_keypoint_time(&mut self, idx: usize, time: f32) -> bool {
        if self.is_endpoint(idx) || idx >= self.keypoints.len() || !time.is_finite() {
            return false;
        }
        let new_t = time.clamp(0.0, 1.0);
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

    /// Sets keypoint `idx`'s value (clamped to hard bounds) and auto-expands
    /// the Y range if the new value falls outside `[y_min, y_max]`.
    pub fn set_keypoint_value(&mut self, idx: usize, value: f32) -> bool {
        if idx >= self.keypoints.len() || !value.is_finite() {
            return false;
        }
        let old = self.keypoints[idx];
        let new_v = self.bounds.clamp_value(value);
        let new_e = self.bounds.clamp_envelope(new_v, old.envelope);
        let changed = (new_v - old.value).abs() > 1e-6 || (new_e - old.envelope).abs() > 1e-6;
        if changed {
            self.keypoints[idx].value = new_v;
            self.keypoints[idx].envelope = new_e;
            self.expand_y_to_fit_keypoints();
        }
        changed
    }

    /// Sets keypoint `idx`'s envelope (non-negative, clamped to fit hard bounds
    /// if applicable) and optionally auto-expands the Y range to fit.
    pub fn set_keypoint_envelope(&mut self, idx: usize, envelope: f32, expand_y: bool) -> bool {
        if idx >= self.keypoints.len() || !envelope.is_finite() {
            return false;
        }
        let old = self.keypoints[idx];
        let new_e = self.bounds.clamp_envelope(old.value, envelope);
        if (new_e - old.envelope).abs() <= 1e-6 {
            return false;
        }
        self.keypoints[idx].envelope = new_e;
        if expand_y {
            self.expand_y_to_fit_keypoints();
        }
        true
    }

    /// Deletes the currently selected keypoint if it is an interior keypoint.
    pub fn delete_selected(&mut self) -> bool {
        if !self.can_delete_selected() {
            return false;
        }
        self.keypoints.remove(self.selected);
        self.selected = self.selected.min(self.keypoints.len() - 1);
        self.edit_field = None;
        true
    }

    /// Resets the sequence to the class default and restores default Y bounds.
    pub fn reset(&mut self) {
        self.keypoints = self.bounds.normalize(&self.default_seq);
        let (lo, hi) = self.bounds.fit_range(&self.keypoints);
        self.y_min = lo;
        self.y_max = hi;
        self.selected = 0;
        self.drag = None;
        self.edit_field = None;
    }

    /// Sets the displayed Y-axis maximum (clamped to hard bounds, must stay > `y_min`).
    pub fn set_y_max(&mut self, v: f32) -> bool {
        if !v.is_finite() {
            return false;
        }
        let v = self.bounds.clamp_value(v);
        if v <= self.y_min + 1e-4 {
            return false;
        }
        self.y_max = v;
        true
    }

    /// Sets the displayed Y-axis minimum (clamped to hard bounds, must stay < `y_max`).
    pub fn set_y_min(&mut self, v: f32) -> bool {
        if !v.is_finite() {
            return false;
        }
        let v = self.bounds.clamp_value(v);
        if v >= self.y_max - 1e-4 {
            return false;
        }
        self.y_min = v;
        true
    }

    fn expand_y_to_fit_keypoints(&mut self) {
        for kp in &self.keypoints {
            let k_lo = self.bounds.clamp_value(kp.value - kp.envelope.max(0.0));
            let k_hi = self.bounds.clamp_value(kp.value + kp.envelope.max(0.0));
            if k_lo < self.y_min {
                self.y_min = k_lo;
            }
            if k_hi > self.y_max {
                self.y_max = k_hi;
            }
        }
        if let Some(hmin) = self.bounds.hard_min {
            self.y_min = self.y_min.max(hmin);
        }
        if let Some(hmax) = self.bounds.hard_max {
            self.y_max = self.y_max.min(hmax);
        }
        if self.y_max - self.y_min < 1e-4 {
            self.y_max = self.y_min + 1.0;
            if let Some(hmax) = self.bounds.hard_max {
                self.y_max = self.y_max.min(hmax);
            }
        }
    }

    /// Inserts a new keypoint at the midpoint of the widest interval adjacent
    /// to the selected keypoint, interpolated linearly along the current curve.
    pub fn insert_midpoint_keypoint(&mut self) -> Option<usize> {
        if self.keypoints.len() >= MAX_KEYPOINTS || self.keypoints.len() < 2 {
            return None;
        }
        let sel = self.selected.min(self.keypoints.len() - 1);
        let left_gap = if sel > 0 {
            self.keypoints[sel].time - self.keypoints[sel - 1].time
        } else {
            -1.0
        };
        let right_gap = if sel + 1 < self.keypoints.len() {
            self.keypoints[sel + 1].time - self.keypoints[sel].time
        } else {
            -1.0
        };
        let (a_idx, b_idx) = if right_gap >= left_gap && sel + 1 < self.keypoints.len() {
            (sel, sel + 1)
        } else if sel > 0 {
            (sel - 1, sel)
        } else {
            (0, 1)
        };
        let a = self.keypoints[a_idx];
        let b = self.keypoints[b_idx];
        let mut t = 0.5 * (a.time + b.time);
        if (b.time - a.time) < 2e-3 {
            // Fall back to the globally widest gap when neighbors are stacked.
            let mut best = (0usize, 1usize, -1.0f32);
            for i in 0..self.keypoints.len() - 1 {
                let g = self.keypoints[i + 1].time - self.keypoints[i].time;
                if g > best.2 {
                    best = (i, i + 1, g);
                }
            }
            let ba = self.keypoints[best.0];
            let bb = self.keypoints[best.1];
            t = 0.5 * (ba.time + bb.time);
            let v = 0.5 * (ba.value + bb.value);
            return self.insert_keypoint(t, v);
        }
        let v = 0.5 * (a.value + b.value);
        self.insert_keypoint(t, v)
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

        let pal = Palette::current();
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let screen = ctx.content_rect();
        let avail_screen = (screen.size() - Vec2::new(16.0, 24.0)).max(Vec2::new(280.0, 240.0));
        let mobile_portrait = mobile && screen.width() < 520.0;

        let win_frame = egui::Frame::window(&ctx.global_style())
            .fill(pal.win_bg)
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(if mobile { 8 } else { 4 }))
            .inner_margin(egui::Margin {
                left: 10,
                right: 10,
                top: 8,
                bottom: 8,
            });

        let title = egui::RichText::new(&self.title)
            .size(if mobile { 13.0 } else { 12.5 })
            .strong()
            .color(pal.text);

        let mut win = egui::Window::new(title)
            .id(egui::Id::new("number_sequence_editor"))
            .collapsible(false)
            .frame(win_frame)
            .open(&mut open);

        if mobile {
            let outer_target = if mobile_portrait {
                Vec2::new(avail_screen.x.min(420.0), avail_screen.y.min(426.0))
            } else {
                Vec2::new(avail_screen.x.min(580.0), avail_screen.y.min(350.0))
            };
            let inner_target = (outer_target - Vec2::new(20.0, 44.0)).max(Vec2::new(260.0, 220.0));
            win = win
                .resizable(false)
                .fixed_size(inner_target)
                .order(egui::Order::Foreground)
                .default_pos(screen.center() - outer_target * 0.5);
        } else {
            let default_sz = Vec2::new(560.0, 296.0).min(avail_screen);
            let min_sz = Vec2::new(460.0, 240.0).min(avail_screen);
            win = win
                .resizable(true)
                .default_size(default_sz)
                .min_size(min_sz);
        }

        win.show(ctx, |ui| {
            // Exact vertical accounting with zero item_spacing prevents any
            // auto-size feedback loop (window never drifts or grows downward).
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let body_sz = ui.available_size();
            let body_w = body_sz.x.max(240.0);

            if mobile {
                self.mobile_body(
                    ui,
                    &pal,
                    body_sz,
                    mobile_portrait,
                    &mut capture_originals,
                    &mut action,
                    &mut close_clicked,
                );
            } else {
                self.desktop_body(
                    ui,
                    &pal,
                    Vec2::new(body_w, body_sz.y.max(180.0)),
                    &mut capture_originals,
                    &mut action,
                    &mut close_clicked,
                );
            }
        });

        // Keyboard shortcuts when no text field is focused: Delete removes selected
        // interior keypoint; Escape closes the window.
        if !had_edit_field && self.edit_field.is_none() && !ctx.egui_wants_keyboard_input() && frame_no > self.opened_frame {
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
            } else if let Some((originals, changed)) = self.slider_drag.take() {
                if changed {
                    action = EditorAction::CommitDrag {
                        originals,
                        sequence: self.sequence(),
                    };
                }
            }
        }

        EditorOutput { open, action }
    }

    fn desktop_body(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        body_sz: Vec2,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
        close_clicked: &mut bool,
    ) {
        let x_labels_h = 18.0;
        let sep_h = 11.0;
        let bottom_h = 28.0;
        let graph_h = (body_sz.y - x_labels_h - sep_h - bottom_h).max(120.0);
        let y_col_w = 52.0;
        let y_gap = 6.0;
        let canvas_w = (body_sz.x - y_col_w - y_gap).max(200.0);

        // Top row: left Y-axis column + right interactive graph & X-axis ticks.
        ui.allocate_ui_with_layout(
            Vec2::new(body_sz.x, graph_h + x_labels_h),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // Left Y-axis column: Y-Max input at top, intermediate tick labels, Y-Min input at bottom.
                ui.allocate_ui_with_layout(
                    Vec2::new(y_col_w, graph_h + x_labels_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let col_rect = ui.allocate_exact_size(Vec2::new(y_col_w, graph_h), Sense::hover()).0;
                        let field_h = 21.0;
                        let top_r = Rect::from_min_size(col_rect.min, Vec2::new(y_col_w, field_h));
                        let bot_r = Rect::from_min_size(
                            Pos2::new(col_rect.min.x, col_rect.max.y - field_h),
                            Vec2::new(y_col_w, field_h),
                        );

                        if let Some(v) = self.num_field_at(ui, pal, top_r, FieldId::YMax, self.y_max, true) {
                            self.set_y_max(v);
                        }
                        if let Some(v) = self.num_field_at(ui, pal, bot_r, FieldId::YMin, self.y_min, true) {
                            self.set_y_min(v);
                        }

                        // Intermediate Y-axis grid labels (25%, 50%, 75%) right-aligned beside graph.
                        let plot_top = col_rect.min.y + GRAPH_PAD.y;
                        let plot_bot = col_rect.max.y - GRAPH_PAD.y;
                        let p = ui.painter();
                        for r in 1..GRAPH_GRID_ROWS {
                            let frac = r as f32 / GRAPH_GRID_ROWS as f32;
                            let y = plot_top + frac * (plot_bot - plot_top);
                            if y > top_r.max.y + 8.0 && y < bot_r.min.y - 8.0 {
                                let val = self.y_max - frac * (self.y_max - self.y_min);
                                p.text(
                                    Pos2::new(col_rect.max.x - 2.0, y),
                                    egui::Align2::RIGHT_CENTER,
                                    fmt_num(val as f64),
                                    FontId::proportional(10.5),
                                    pal.text_dim,
                                );
                            }
                        }
                    },
                );

                ui.add_space(y_gap);

                // Right column: interactive curve graph + X-axis Time tick marks & labels.
                ui.allocate_ui_with_layout(
                    Vec2::new(canvas_w, graph_h + x_labels_h),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let (canvas_rect, resp) = ui.allocate_exact_size(
                            Vec2::new(canvas_w, graph_h),
                            Sense::click_and_drag(),
                        );
                        let plot = Rect::from_min_max(
                            canvas_rect.min + GRAPH_PAD,
                            canvas_rect.max - GRAPH_PAD,
                        );
                        self.handle_graph_input(ui, canvas_rect, plot, &resp, false, capture_originals, action);
                        self.paint_graph(ui, pal, canvas_rect, plot, resp.hover_pos(), false, false);

                        let (tick_rect, _) = ui.allocate_exact_size(Vec2::new(canvas_w, x_labels_h), Sense::hover());
                        paint_x_axis_ticks(ui.painter(), pal, plot, tick_rect);
                    },
                );
            },
        );

        // Clean 1px Studio divider line.
        let (sep_r, _) = ui.allocate_exact_size(Vec2::new(body_sz.x, sep_h), Sense::hover());
        ui.painter().hline(
            sep_r.x_range(),
            sep_r.center().y,
            Stroke::new(1.0, pal.divider),
        );

        // Bottom controls bar (Roblox Studio layout: Time / Value / Envelope left; Delete / Reset / Close right).
        // Trailing 10px padding keeps the Close button clear of the bottom-right resize grip.
        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let sel_kp = self.keypoints[sel_idx];
        let is_ep = self.is_endpoint(sel_idx);
        let can_del = self.can_delete_selected();

        ui.allocate_ui_with_layout(
            Vec2::new(body_sz.x, bottom_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);

                ui.label(egui::RichText::new("Time").size(UI_FONT).color(pal.text_dim));
                if let Some(v) = self.num_field(ui, pal, FieldId::Time, sel_kp.time, 52.0, 22.0, !is_ep) {
                    if self.set_keypoint_time(sel_idx, v) {
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                }

                ui.add_space(4.0);
                ui.label(egui::RichText::new("Value").size(UI_FONT).color(pal.text_dim));
                if let Some(v) = self.num_field(ui, pal, FieldId::Value, sel_kp.value, 56.0, 22.0, true) {
                    if self.set_keypoint_value(sel_idx, v) {
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                }

                ui.add_space(4.0);
                ui.label(egui::RichText::new("Envelope").size(UI_FONT).color(pal.text_dim));
                if let Some(v) = self.num_field(ui, pal, FieldId::Envelope, sel_kp.envelope, 52.0, 22.0, true) {
                    if self.set_keypoint_envelope(sel_idx, v, true) {
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                    ui.add_space(10.0);
                    if studio_btn(ui, pal, "Close", Vec2::new(56.0, 24.0), true, BtnTone::Primary).clicked() {
                        *close_clicked = true;
                    }
                    if studio_btn(ui, pal, "Reset", Vec2::new(54.0, 24.0), true, BtnTone::Normal).clicked() {
                        self.reset();
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                    if studio_btn(ui, pal, "Delete", Vec2::new(56.0, 24.0), can_del, BtnTone::Normal).clicked()
                        && self.delete_selected()
                    {
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                });
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn mobile_body(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        body_sz: Vec2,
        portrait: bool,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
        close_clicked: &mut bool,
    ) {
        let body_w = body_sz.x.max(240.0);
        let toolbar_h = 30.0;
        let x_labels_h = 16.0;
        let sep_h = 9.0;
        let sliders_h = if portrait { 84.0 } else { 56.0 };
        let footer_h = 32.0;
        let gaps_h = 14.0;
        let graph_h = (body_sz.y - toolbar_h - x_labels_h - sep_h - sliders_h - footer_h - gaps_h)
            .clamp(108.0, 220.0);

        // 1. Mobile quick-control strip: Keypoint stepper [◀ Pt i/n ▶] + [+ Add] + [Point | Env] mode.
        let kp_len = self.keypoints.len();
        let sel_idx = self.selected.min(kp_len.saturating_sub(1));
        ui.allocate_ui_with_layout(
            Vec2::new(body_w, toolbar_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);

                if studio_btn(ui, pal, "◀", Vec2::new(28.0, 26.0), sel_idx > 0, BtnTone::Normal).clicked() {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    self.selected = sel_idx.saturating_sub(1);
                    self.edit_field = None;
                }
                let pt_lbl = format!("Pt {}/{}", sel_idx + 1, kp_len);
                ui.add_sized(
                    [48.0, 26.0],
                    egui::Label::new(egui::RichText::new(pt_lbl).size(11.5).strong().color(pal.text)),
                );
                if studio_btn(ui, pal, "▶", Vec2::new(28.0, 26.0), sel_idx + 1 < kp_len, BtnTone::Normal).clicked() {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    self.selected = (sel_idx + 1).min(kp_len - 1);
                    self.edit_field = None;
                }

                let can_add = kp_len < MAX_KEYPOINTS;
                if studio_btn(ui, pal, "+ Add", Vec2::new(50.0, 26.0), can_add, BtnTone::Normal).clicked() {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    if self.insert_midpoint_keypoint().is_some() {
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                }

                // Right-aligned [Point | Env] drag-mode segmented switch.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                    let env_on = self.mobile_env_mode;
                    if studio_btn(
                        ui,
                        pal,
                        "Env",
                        Vec2::new(44.0, 26.0),
                        true,
                        if env_on { BtnTone::Primary } else { BtnTone::Normal },
                    )
                    .clicked()
                    {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.mobile_env_mode = true;
                    }
                    if studio_btn(
                        ui,
                        pal,
                        "Point",
                        Vec2::new(48.0, 26.0),
                        true,
                        if !env_on { BtnTone::Primary } else { BtnTone::Normal },
                    )
                    .clicked()
                    {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.mobile_env_mode = false;
                    }
                });
            },
        );
        ui.add_space(6.0);

        // 2. Interactive curve graph (full width on portrait with inside-left Y ticks; side Y column on landscape).
        if portrait {
            let (canvas_rect, resp) = ui.allocate_exact_size(
                Vec2::new(body_w, graph_h),
                Sense::click_and_drag(),
            );
            let plot = Rect::from_min_max(
                Pos2::new(canvas_rect.min.x + 34.0, canvas_rect.min.y + GRAPH_PAD.y),
                Pos2::new(canvas_rect.max.x - GRAPH_PAD.x, canvas_rect.max.y - GRAPH_PAD.y),
            );
            self.handle_graph_input(ui, canvas_rect, plot, &resp, true, capture_originals, action);
            self.paint_graph(ui, pal, canvas_rect, plot, resp.hover_pos(), true, true);

            let (tick_rect, _) = ui.allocate_exact_size(Vec2::new(body_w, x_labels_h), Sense::hover());
            paint_x_axis_ticks(ui.painter(), pal, plot, tick_rect);
        } else {
            let y_col_w = 48.0;
            let y_gap = 6.0;
            let canvas_w = (body_w - y_col_w - y_gap).max(180.0);
            ui.allocate_ui_with_layout(
                Vec2::new(body_w, graph_h + x_labels_h),
                egui::Layout::left_to_right(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ui.allocate_ui_with_layout(
                        Vec2::new(y_col_w, graph_h + x_labels_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let col_rect = ui.allocate_exact_size(Vec2::new(y_col_w, graph_h), Sense::hover()).0;
                            let fh = 22.0;
                            let top_r = Rect::from_min_size(col_rect.min, Vec2::new(y_col_w, fh));
                            let bot_r = Rect::from_min_size(
                                Pos2::new(col_rect.min.x, col_rect.max.y - fh),
                                Vec2::new(y_col_w, fh),
                            );
                            if let Some(v) = self.num_field_at(ui, pal, top_r, FieldId::YMax, self.y_max, true) {
                                self.set_y_max(v);
                            }
                            if let Some(v) = self.num_field_at(ui, pal, bot_r, FieldId::YMin, self.y_min, true) {
                                self.set_y_min(v);
                            }
                        },
                    );
                    ui.add_space(y_gap);
                    ui.allocate_ui_with_layout(
                        Vec2::new(canvas_w, graph_h + x_labels_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            let (canvas_rect, resp) = ui.allocate_exact_size(
                                Vec2::new(canvas_w, graph_h),
                                Sense::click_and_drag(),
                            );
                            let plot = Rect::from_min_max(
                                canvas_rect.min + GRAPH_PAD,
                                canvas_rect.max - GRAPH_PAD,
                            );
                            self.handle_graph_input(ui, canvas_rect, plot, &resp, true, capture_originals, action);
                            self.paint_graph(ui, pal, canvas_rect, plot, resp.hover_pos(), true, false);
                            let (tick_rect, _) = ui.allocate_exact_size(Vec2::new(canvas_w, x_labels_h), Sense::hover());
                            paint_x_axis_ticks(ui.painter(), pal, plot, tick_rect);
                        },
                    );
                },
            );
        }

        // Divider.
        let (sep_r, _) = ui.allocate_exact_size(Vec2::new(body_w, sep_h), Sense::hover());
        ui.painter().hline(sep_r.x_range(), sep_r.center().y, Stroke::new(1.0, pal.divider));

        // 3. Thumb-friendly precision sliders + editable boxes for the selected keypoint.
        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let sel_kp = self.keypoints[sel_idx];
        let is_ep = self.is_endpoint(sel_idx);
        let time_lo = if sel_idx > 0 { self.keypoints[sel_idx - 1].time } else { 0.0 };
        let time_hi = if sel_idx + 1 < self.keypoints.len() { self.keypoints[sel_idx + 1].time } else { 1.0 };
        let max_env = {
            let span = (self.y_max - self.y_min).max(0.5);
            let bound_cap = match (self.bounds.hard_min, self.bounds.hard_max) {
                (Some(lo), Some(hi)) => (hi - sel_kp.value).max(sel_kp.value - lo).max(0.0),
                _ => span,
            };
            bound_cap.max(sel_kp.envelope).max(0.1)
        };

        let mut any_slider_active = false;
        let row_h = 26.0;
        if portrait {
            // 3 clean rows: Time, Value, Envelope (each with label + thumb slider + editable value).
            ui.allocate_ui_with_layout(
                Vec2::new(body_w, sliders_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
                    let mut t_val = sel_kp.time;
                    if self.mobile_slider_row(
                        ui, pal, body_w, row_h, "Time", FieldId::Time, &mut t_val, time_lo..=time_hi, !is_ep,
                        &mut any_slider_active, capture_originals, action,
                    ) {
                        if self.set_keypoint_time(sel_idx, t_val) {
                            self.emit_slider_or_discrete(any_slider_active, action);
                        }
                    }

                    let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                    let mut v_val = self.keypoints[sel_idx].value;
                    if self.mobile_slider_row(
                        ui, pal, body_w, row_h, "Value", FieldId::Value, &mut v_val, self.y_min..=self.y_max, true,
                        &mut any_slider_active, capture_originals, action,
                    ) {
                        if self.set_keypoint_value(sel_idx, v_val) {
                            self.emit_slider_or_discrete(any_slider_active, action);
                        }
                    }

                    let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                    let mut e_val = self.keypoints[sel_idx].envelope;
                    if self.mobile_slider_row(
                        ui, pal, body_w, row_h, "Env", FieldId::Envelope, &mut e_val, 0.0..=max_env, true,
                        &mut any_slider_active, capture_originals, action,
                    ) {
                        if self.set_keypoint_envelope(sel_idx, e_val, !any_slider_active) {
                            self.emit_slider_or_discrete(any_slider_active, action);
                        }
                    }
                },
            );
        } else {
            // Compact 2-row landscape sliders.
            let half_w = ((body_w - 8.0) * 0.5).floor();
            ui.allocate_ui_with_layout(
                Vec2::new(body_w, sliders_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                        let mut t_val = sel_kp.time;
                        if self.mobile_slider_row(
                            ui, pal, half_w, row_h, "Time", FieldId::Time, &mut t_val, time_lo..=time_hi, !is_ep,
                            &mut any_slider_active, capture_originals, action,
                        ) {
                            if self.set_keypoint_time(sel_idx, t_val) {
                                self.emit_slider_or_discrete(any_slider_active, action);
                            }
                        }
                        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                        let mut v_val = self.keypoints[sel_idx].value;
                        if self.mobile_slider_row(
                            ui, pal, half_w, row_h, "Val", FieldId::Value, &mut v_val, self.y_min..=self.y_max, true,
                            &mut any_slider_active, capture_originals, action,
                        ) {
                            if self.set_keypoint_value(sel_idx, v_val) {
                                self.emit_slider_or_discrete(any_slider_active, action);
                            }
                        }
                    });
                    let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                    let mut e_val = self.keypoints[sel_idx].envelope;
                    if self.mobile_slider_row(
                        ui, pal, body_w, row_h, "Env", FieldId::Envelope, &mut e_val, 0.0..=max_env, true,
                        &mut any_slider_active, capture_originals, action,
                    ) {
                        if self.set_keypoint_envelope(sel_idx, e_val, !any_slider_active) {
                            self.emit_slider_or_discrete(any_slider_active, action);
                        }
                    }
                },
            );
        }

        // Commit pending slider drag once finger lifts.
        if !any_slider_active && !ui.input(|i| i.pointer.primary_down()) {
            if let Some((originals, changed)) = self.slider_drag.take() {
                if changed {
                    *action = EditorAction::CommitDrag {
                        originals,
                        sequence: self.sequence(),
                    };
                }
            }
        }

        ui.add_space(6.0);

        // 4. Mobile footer: compact Y-range (portrait) + Delete / Reset / Done.
        let can_del = self.can_delete_selected();
        ui.allocate_ui_with_layout(
            Vec2::new(body_w, footer_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                if portrait {
                    ui.label(egui::RichText::new("Y").size(11.5).color(pal.text_dim));
                    if let Some(v) = self.num_field(ui, pal, FieldId::YMin, self.y_min, 42.0, 26.0, true) {
                        self.set_y_min(v);
                    }
                    ui.label(egui::RichText::new("–").size(11.5).color(pal.text_dim));
                    if let Some(v) = self.num_field(ui, pal, FieldId::YMax, self.y_max, 42.0, 26.0, true) {
                        self.set_y_max(v);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 0.0);
                    if studio_btn(ui, pal, "Done", Vec2::new(56.0, 28.0), true, BtnTone::Primary).clicked() {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        *close_clicked = true;
                    }
                    if studio_btn(ui, pal, "Reset", Vec2::new(52.0, 28.0), true, BtnTone::Normal).clicked() {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.reset();
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                    if studio_btn(ui, pal, "Del", Vec2::new(44.0, 28.0), can_del, BtnTone::Danger).clicked()
                        && self.delete_selected()
                    {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        *action = EditorAction::CommitDiscrete(self.sequence());
                    }
                });
            },
        );
    }

    fn emit_slider_or_discrete(&mut self, slider_active: bool, action: &mut EditorAction) {
        if slider_active {
            if let Some((_, ref mut changed)) = self.slider_drag {
                *changed = true;
            }
            *action = EditorAction::Live(self.sequence());
        } else {
            *action = EditorAction::CommitDiscrete(self.sequence());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mobile_slider_row(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        width: f32,
        height: f32,
        label: &str,
        id: FieldId,
        val: &mut f32,
        range: std::ops::RangeInclusive<f32>,
        enabled: bool,
        any_slider_active: &mut bool,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        _action: &mut EditorAction,
    ) -> bool {
        let mut changed = false;
        let label_w = 38.0;
        let field_w = 56.0;
        let slider_w = (width - label_w - field_w - 14.0).max(52.0);
        ui.allocate_ui_with_layout(
            Vec2::new(width, height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                ui.add_sized(
                    [label_w, height],
                    egui::Label::new(
                        egui::RichText::new(label)
                            .size(11.5)
                            .color(if enabled { pal.text_dim } else { pal.text_dim.gamma_multiply(0.5) }),
                    ),
                );
                let lo = *range.start();
                let hi = (*range.end()).max(lo + 1e-5);
                let mut sv = val.clamp(lo, hi);
                ui.spacing_mut().slider_width = slider_w;
                let sresp = ui.add_enabled(
                    enabled,
                    egui::Slider::new(&mut sv, lo..=hi)
                        .show_value(false)
                        .clamping(egui::SliderClamping::Always),
                );
                if sresp.drag_started() && self.slider_drag.is_none() {
                    self.slider_drag = Some((capture_originals(), false));
                }
                if sresp.dragged() || sresp.is_pointer_button_down_on() {
                    *any_slider_active = true;
                }
                if sresp.changed() {
                    if self.slider_drag.is_none() {
                        self.slider_drag = Some((capture_originals(), false));
                    }
                    *any_slider_active = true;
                    *val = sv;
                    changed = true;
                }
                if let Some(typed) = self.num_field(ui, pal, id, *val, field_w, 22.0, enabled) {
                    *val = typed;
                    changed = true;
                }
            },
        );
        changed
    }

    fn num_field(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        id: FieldId,
        value: f32,
        width: f32,
        height: f32,
        enabled: bool,
    ) -> Option<f32> {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        self.num_field_at(ui, pal, rect, id, value, enabled)
    }

    fn num_field_at(
        &mut self,
        ui: &mut egui::Ui,
        pal: &Palette,
        rect: Rect,
        id: FieldId,
        value: f32,
        enabled: bool,
    ) -> Option<f32> {
        let eid = egui::Id::new(("nseq_field", id as u8));
        let focused = ui.ctx().memory(|m| m.has_focus(eid));
        let p = ui.painter();
        let bg = if enabled { pal.input_bg } else { pal.input_disabled_bg };
        let stroke = if focused && enabled {
            Stroke::new(1.2, pal.accent)
        } else {
            Stroke::new(1.0, pal.graph_border)
        };
        p.rect_filled(rect, CornerRadius::same(2), bg);
        p.rect_stroke(rect, CornerRadius::same(2), stroke, StrokeKind::Inside);

        let mut text = match &self.edit_field {
            Some((fid, s)) if *fid == id && enabled => s.clone(),
            _ => fmt_num(value as f64),
        };
        let inner = rect.shrink2(Vec2::new(4.0, 2.0));
        let resp = ui.put(
            inner,
            egui::TextEdit::singleline(&mut text)
                .id(eid)
                .interactive(enabled)
                .frame(egui::Frame::NONE)
                .font(FontId::proportional(UI_FONT))
                .text_color(if enabled { pal.text } else { pal.text_dim }),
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

    fn time_to_x(&self, plot: Rect, t: f32) -> f32 {
        plot.min.x + t.clamp(0.0, 1.0) * plot.width()
    }

    fn x_to_time(&self, plot: Rect, x: f32) -> f32 {
        ((x - plot.min.x) / plot.width().max(1.0)).clamp(0.0, 1.0)
    }

    fn value_to_y(&self, plot: Rect, v: f32) -> f32 {
        let span = (self.y_max - self.y_min).max(1e-6);
        plot.max.y - ((v - self.y_min) / span) * plot.height()
    }

    fn y_to_value(&self, plot: Rect, y: f32) -> f32 {
        let span = (self.y_max - self.y_min).max(1e-6);
        self.y_min + ((plot.max.y - y) / plot.height().max(1.0)) * span
    }

    /// Screen positions of the selected keypoint's top & bottom envelope handles.
    /// Returns `(Option<(handle_pos, actual_y)>, Option<(handle_pos, actual_y)>)`.
    fn selected_env_handles(&self, canvas: Rect, plot: Rect) -> (Option<(Pos2, f32)>, Option<(Pos2, f32)>) {
        let idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let kp = self.keypoints[idx];
        let x = self.time_to_x(plot, kp.time);
        let cy = self.value_to_y(plot, kp.value);
        let min_off = if rustudio_core::rustudio_settings::mobile_ui() {
            20.0
        } else {
            MIN_ENV_HANDLE_PX
        };

        let show_top = !self.bounds.hard_max.is_some_and(|hm| kp.value >= hm - 1e-6);
        let show_bot = !self.bounds.hard_min.is_some_and(|hl| kp.value <= hl + 1e-6);

        let top = show_top.then(|| {
            let actual_y = self.value_to_y(plot, self.bounds.clamp_value(kp.value + kp.envelope));
            let handle_y = actual_y.min(cy - min_off).clamp(canvas.min.y + 6.0, canvas.max.y - 6.0);
            (Pos2::new(x, handle_y), actual_y)
        });
        let bot = show_bot.then(|| {
            let actual_y = self.value_to_y(plot, self.bounds.clamp_value(kp.value - kp.envelope));
            let handle_y = actual_y.max(cy + min_off).clamp(canvas.min.y + 6.0, canvas.max.y - 6.0);
            (Pos2::new(x, handle_y), actual_y)
        });
        (top, bot)
    }

    fn hit_test_keypoint(&self, plot: Rect, pos: Pos2) -> Option<usize> {
        let hit_r = if rustudio_core::rustudio_settings::mobile_ui() { 22.0 } else { HIT_RADIUS };
        let mut best: Option<(usize, f32)> = None;
        for (i, kp) in self.keypoints.iter().enumerate() {
            let p = Pos2::new(self.time_to_x(plot, kp.time), self.value_to_y(plot, kp.value));
            let d = p.distance(pos);
            if d <= hit_r && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        best.map(|(i, _)| i)
    }

    fn hit_test_env_handle(&self, canvas: Rect, plot: Rect, pos: Pos2) -> Option<DragKind> {
        let hit_r = if rustudio_core::rustudio_settings::mobile_ui() { 22.0 } else { HIT_RADIUS };
        let idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let (top, bot) = self.selected_env_handles(canvas, plot);
        let top_d = top.map(|(p, ay)| (p.distance(pos), ay - p.y)).filter(|(d, _)| *d <= hit_r);
        let bot_d = bot.map(|(p, ay)| (p.distance(pos), ay - p.y)).filter(|(d, _)| *d <= hit_r);
        match (top_d, bot_d) {
            (Some((td, toff)), Some((bd, boff))) => {
                if td <= bd {
                    Some(DragKind::EnvelopeTop { idx, y_offset: toff })
                } else {
                    Some(DragKind::EnvelopeBottom { idx, y_offset: boff })
                }
            }
            (Some((_, toff)), None) => Some(DragKind::EnvelopeTop { idx, y_offset: toff }),
            (None, Some((_, boff))) => Some(DragKind::EnvelopeBottom { idx, y_offset: boff }),
            (None, None) => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_graph_input(
        &mut self,
        ui: &mut egui::Ui,
        canvas: Rect,
        plot: Rect,
        resp: &egui::Response,
        mobile: bool,
        capture_originals: &mut impl FnMut() -> Vec<(Ref, Option<Variant>)>,
        action: &mut EditorAction,
    ) {
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let primary_pressed = ui.input(|i| i.pointer.primary_pressed());
        let primary_down = ui.input(|i| i.pointer.primary_down());

        // Start a drag (or insert + drag) on primary press inside the canvas.
        if primary_pressed && resp.is_pointer_button_down_on() && self.drag.is_none() {
            if let Some(pos) = pointer.filter(|p| canvas.contains(*p)) {
                self.edit_field = None;
                if mobile && self.mobile_env_mode {
                    // In Mobile "Env" mode: tapping another keypoint switches selection;
                    // dragging vertically anywhere smoothly adjusts the selected envelope.
                    if let Some(idx) = self.hit_test_keypoint(plot, pos) {
                        if idx != self.selected {
                            self.selected = idx;
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        }
                    }
                    let idx = self.selected.min(self.keypoints.len().saturating_sub(1));
                    self.drag = Some(DragState {
                        kind: DragKind::EnvelopeScrub {
                            idx,
                            start_y: pos.y,
                            start_env: self.keypoints[idx].envelope,
                        },
                        originals: capture_originals(),
                        changed: false,
                    });
                } else if let Some(idx) = self.hit_test_keypoint(plot, pos) {
                    self.selected = idx;
                    if mobile {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    }
                    self.drag = Some(DragState {
                        kind: DragKind::Keypoint(idx),
                        originals: capture_originals(),
                        changed: false,
                    });
                } else if let Some(env_kind) = self.hit_test_env_handle(canvas, plot, pos) {
                    if mobile {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    }
                    self.drag = Some(DragState {
                        kind: env_kind,
                        originals: capture_originals(),
                        changed: false,
                    });
                } else if self.keypoints.len() < MAX_KEYPOINTS {
                    let originals = capture_originals();
                    let t = self.x_to_time(plot, pos.x);
                    let v = self.y_to_value(plot, pos.y).clamp(self.y_min, self.y_max);
                    if let Some(new_idx) = self.insert_keypoint(t, v) {
                        if mobile {
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        }
                        self.drag = Some(DragState {
                            kind: DragKind::Keypoint(new_idx),
                            originals,
                            changed: true,
                        });
                        *action = EditorAction::Live(self.sequence());
                    }
                }
            }
        }

        // Update active drag while pointer is held.
        if primary_down && self.drag.is_some() {
            if let Some(pos) = pointer {
                let kind = self.drag.as_ref().unwrap().kind;
                let changed = match kind {
                    DragKind::Keypoint(idx) => {
                        let t = self.x_to_time(plot, pos.x);
                        let v = self.y_to_value(plot, pos.y).clamp(self.y_min, self.y_max);
                        self.move_keypoint(idx, t, v)
                    }
                    DragKind::EnvelopeTop { idx, y_offset } => {
                        let val_at_ptr = self.y_to_value(plot, pos.y + y_offset);
                        let kp_val = self.keypoints[idx].value;
                        let env = (val_at_ptr - kp_val).max(0.0);
                        self.set_keypoint_envelope(idx, env, false)
                    }
                    DragKind::EnvelopeBottom { idx, y_offset } => {
                        let val_at_ptr = self.y_to_value(plot, pos.y + y_offset);
                        let kp_val = self.keypoints[idx].value;
                        let env = (kp_val - val_at_ptr).max(0.0);
                        self.set_keypoint_envelope(idx, env, false)
                    }
                    DragKind::EnvelopeScrub { idx, start_y, start_env } => {
                        let span = (self.y_max - self.y_min).max(1e-4);
                        let delta_val = ((start_y - pos.y) / plot.height().max(1.0)) * span;
                        let env = (start_env + delta_val).max(0.0);
                        self.set_keypoint_envelope(idx, env, false)
                    }
                };
                if changed {
                    if let Some(d) = self.drag.as_mut() {
                        d.changed = true;
                    }
                    *action = EditorAction::Live(self.sequence());
                }
            }
        }

        // Finish drag when primary button is released.
        if !primary_down && self.drag.is_some() {
            if let Some(d) = self.drag.take() {
                if d.changed {
                    *action = EditorAction::CommitDrag {
                        originals: d.originals,
                        sequence: self.sequence(),
                    };
                }
            }
        }

        // Cursor feedback (desktop).
        if !mobile {
            if let Some(d) = &self.drag {
                let icon = match d.kind {
                    DragKind::Keypoint(idx) if self.is_endpoint(idx) => CursorIcon::ResizeVertical,
                    DragKind::Keypoint(_) => CursorIcon::Grabbing,
                    DragKind::EnvelopeTop { .. }
                    | DragKind::EnvelopeBottom { .. }
                    | DragKind::EnvelopeScrub { .. } => CursorIcon::ResizeVertical,
                };
                ui.ctx().set_cursor_icon(icon);
            } else if let Some(hover) = resp.hover_pos() {
                if let Some(idx) = self.hit_test_keypoint(plot, hover) {
                    ui.ctx().set_cursor_icon(if self.is_endpoint(idx) {
                        CursorIcon::ResizeVertical
                    } else {
                        CursorIcon::Grab
                    });
                } else if self.hit_test_env_handle(canvas, plot, hover).is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
                } else if self.keypoints.len() < MAX_KEYPOINTS {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_graph(
        &self,
        ui: &egui::Ui,
        pal: &Palette,
        canvas: Rect,
        plot: Rect,
        hover: Option<Pos2>,
        mobile: bool,
        inside_y_labels: bool,
    ) {
        let painter = ui.painter_at(canvas);
        painter.rect_filled(canvas, CornerRadius::same(2), pal.graph_bg);
        painter.rect_stroke(canvas, CornerRadius::same(2), Stroke::new(1.0, pal.graph_border), StrokeKind::Inside);

        // Crisp Roblox Studio-style solid 10x4 grid (major lines at 0.2 steps and 25% rows).
        for c in 0..=GRAPH_GRID_COLS {
            let x = plot.min.x + (c as f32 / GRAPH_GRID_COLS as f32) * plot.width();
            let major = c % 2 == 0;
            painter.line_segment(
                [Pos2::new(x, plot.min.y), Pos2::new(x, plot.max.y)],
                Stroke::new(1.0, if major { pal.grid_major } else { pal.grid_minor }),
            );
        }
        for r in 0..=GRAPH_GRID_ROWS {
            let y = plot.min.y + (r as f32 / GRAPH_GRID_ROWS as f32) * plot.height();
            let major = r == 0 || r == GRAPH_GRID_ROWS || r * 2 == GRAPH_GRID_ROWS;
            painter.line_segment(
                [Pos2::new(plot.min.x, y), Pos2::new(plot.max.x, y)],
                Stroke::new(1.0, if major { pal.grid_major } else { pal.grid_minor }),
            );
            if inside_y_labels {
                let val = self.y_max - (r as f32 / GRAPH_GRID_ROWS as f32) * (self.y_max - self.y_min);
                painter.text(
                    Pos2::new(plot.min.x - 4.0, y),
                    egui::Align2::RIGHT_CENTER,
                    fmt_num(val as f64),
                    FontId::proportional(9.5),
                    pal.text_dim,
                );
            }
        }

        // Zero reference line when 0 is strictly inside (y_min, y_max).
        if self.y_min < 0.0 && self.y_max > 0.0 {
            let zy = self.value_to_y(plot, 0.0);
            painter.line_segment(
                [Pos2::new(plot.min.x, zy), Pos2::new(plot.max.x, zy)],
                Stroke::new(1.0, pal.zero_line),
            );
        }

        // Hover crosshair + ghost insertion guide (desktop only, when not dragging or over a node).
        if !mobile && self.drag.is_none() {
            if let Some(h) = hover.filter(|p| plot.contains(*p)) {
                if self.hit_test_keypoint(plot, h).is_none()
                    && self.hit_test_env_handle(canvas, plot, h).is_none()
                    && self.keypoints.len() < MAX_KEYPOINTS
                {
                    let guide = pal.text_dim.gamma_multiply(0.32);
                    painter.line_segment([Pos2::new(h.x, plot.min.y), Pos2::new(h.x, plot.max.y)], Stroke::new(1.0, guide));
                    painter.line_segment([Pos2::new(plot.min.x, h.y), Pos2::new(plot.max.x, h.y)], Stroke::new(1.0, guide));
                    painter.circle_stroke(h, 3.5, Stroke::new(1.2, pal.accent.gamma_multiply(0.75)));
                }
            }
        }

        // Shaded envelope band (value - envelope .. value + envelope).
        if self.keypoints.len() >= 2 {
            let mut mesh = egui::Mesh::default();
            let mut top_pts = Vec::with_capacity(self.keypoints.len());
            let mut bot_pts = Vec::with_capacity(self.keypoints.len());
            let mut any_env = false;

            for kp in &self.keypoints {
                let x = self.time_to_x(plot, kp.time);
                let hi = self.bounds.clamp_value(kp.value + kp.envelope.max(0.0));
                let lo = self.bounds.clamp_value(kp.value - kp.envelope.max(0.0));
                if kp.envelope > 1e-6 {
                    any_env = true;
                }
                top_pts.push(Pos2::new(x, self.value_to_y(plot, hi)));
                bot_pts.push(Pos2::new(x, self.value_to_y(plot, lo)));
            }

            if any_env {
                for i in 0..self.keypoints.len() - 1 {
                    let base = mesh.vertices.len() as u32;
                    for p in [top_pts[i], top_pts[i + 1], bot_pts[i + 1], bot_pts[i]] {
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: p,
                            uv: egui::epaint::WHITE_UV,
                            color: pal.env_fill,
                        });
                    }
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base, base + 2, base + 3);
                }
                painter.add(egui::Shape::mesh(mesh));
                for i in 0..self.keypoints.len() - 1 {
                    painter.line_segment([top_pts[i], top_pts[i + 1]], Stroke::new(1.2, pal.env_stroke));
                    painter.line_segment([bot_pts[i], bot_pts[i + 1]], Stroke::new(1.2, pal.env_stroke));
                }
            }

            // Piecewise-linear main curve.
            let curve_pts: Vec<Pos2> = self
                .keypoints
                .iter()
                .map(|kp| Pos2::new(self.time_to_x(plot, kp.time), self.value_to_y(plot, kp.value)))
                .collect();
            for seg in curve_pts.windows(2) {
                painter.line_segment([seg[0], seg[1]], Stroke::new(2.0, pal.curve));
            }
        }

        // Sleek Roblox Studio-style vertical envelope stem + ▲ / ▼ triangle handles on the selected keypoint.
        let sel_idx = self.selected.min(self.keypoints.len().saturating_sub(1));
        let sel_kp = self.keypoints[sel_idx];
        let sel_center = Pos2::new(
            self.time_to_x(plot, sel_kp.time),
            self.value_to_y(plot, sel_kp.value),
        );
        let (top_h, bot_h) = self.selected_env_handles(canvas, plot);
        let hovered_env = if mobile {
            None
        } else {
            hover.and_then(|h| self.hit_test_env_handle(canvas, plot, h))
        };
        let tri_half_w = if mobile { 6.0 } else { 4.5 };
        let tri_h = if mobile { 6.5 } else { 5.0 };
        for (is_top, handle) in [(true, top_h), (false, bot_h)] {
            if let Some((hp, _)) = handle {
                painter.line_segment([sel_center, hp], Stroke::new(1.2, pal.env_stroke));
                let active = (mobile && self.mobile_env_mode)
                    || match self.drag.as_ref().map(|d| d.kind) {
                        Some(DragKind::EnvelopeTop { .. }) => is_top,
                        Some(DragKind::EnvelopeBottom { .. }) => !is_top,
                        Some(DragKind::EnvelopeScrub { .. }) => true,
                        _ => match hovered_env {
                            Some(DragKind::EnvelopeTop { .. }) => is_top,
                            Some(DragKind::EnvelopeBottom { .. }) => !is_top,
                            _ => false,
                        },
                    };
                let fill = if active { pal.env_handle_hot } else { pal.env_handle };
                let pts = if is_top {
                    vec![
                        Pos2::new(hp.x, hp.y - tri_h * 0.55),
                        Pos2::new(hp.x - tri_half_w, hp.y + tri_h * 0.45),
                        Pos2::new(hp.x + tri_half_w, hp.y + tri_h * 0.45),
                    ]
                } else {
                    vec![
                        Pos2::new(hp.x, hp.y + tri_h * 0.55),
                        Pos2::new(hp.x - tri_half_w, hp.y - tri_h * 0.45),
                        Pos2::new(hp.x + tri_half_w, hp.y - tri_h * 0.45),
                    ]
                };
                painter.add(egui::Shape::convex_polygon(pts, fill, Stroke::NONE));
            }
        }

        // Authentic Roblox Studio square keypoint handles (selected drawn last on top).
        let hovered_kp = if mobile { None } else { hover.and_then(|h| self.hit_test_keypoint(plot, h)) };
        let base_sz = if mobile { 11.0 } else { 8.5 };
        let sel_sz = if mobile { 13.5 } else { 10.5 };
        for pass in [false, true] {
            for (i, kp) in self.keypoints.iter().enumerate() {
                let is_sel = i == sel_idx;
                if is_sel != pass {
                    continue;
                }
                let center = Pos2::new(self.time_to_x(plot, kp.time), self.value_to_y(plot, kp.value));
                let sz = if is_sel { sel_sz } else { base_sz };
                let r = Rect::from_center_size(center, Vec2::splat(sz));
                if is_sel {
                    painter.rect_filled(
                        r.expand(3.0),
                        CornerRadius::same(3),
                        pal.node_selected.gamma_multiply(0.28),
                    );
                    painter.rect_filled(r, CornerRadius::same(2), pal.node_selected);
                    painter.rect_stroke(r, CornerRadius::same(2), Stroke::new(1.5, pal.node_selected_ring), StrokeKind::Outside);
                } else {
                    let fill = if hovered_kp == Some(i) { pal.node_hover } else { pal.node_fill };
                    painter.rect_filled(r, CornerRadius::same(1), fill);
                    painter.rect_stroke(r, CornerRadius::same(1), Stroke::new(1.4, pal.node_stroke), StrokeKind::Inside);
                }
            }
        }

        // Live top-center coordinate badge while dragging (stays clear of finger/cursor).
        if self.drag.is_some() || self.slider_drag.is_some() {
            let badge_text = if sel_kp.envelope > 1e-4 {
                format!(
                    "Time {}  ·  Value {}  ·  Env ±{}",
                    fmt_num(sel_kp.time as f64),
                    fmt_num(sel_kp.value as f64),
                    fmt_num(sel_kp.envelope as f64),
                )
            } else {
                format!(
                    "Time {}  ·  Value {}",
                    fmt_num(sel_kp.time as f64),
                    fmt_num(sel_kp.value as f64),
                )
            };
            let font = FontId::proportional(11.0);
            let galley = painter.layout_no_wrap(badge_text, font, pal.text);
            let pad = Vec2::new(8.0, 3.0);
            let br = Rect::from_center_size(
                Pos2::new(canvas.center().x, canvas.min.y + 13.0),
                galley.size() + pad * 2.0,
            );
            painter.rect_filled(br, CornerRadius::same(4), pal.badge_bg);
            painter.rect_stroke(br, CornerRadius::same(4), Stroke::new(1.0, pal.graph_border), StrokeKind::Inside);
            painter.galley(br.min + pad, galley, pal.text);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BtnTone {
    Normal,
    Primary,
    Danger,
}

fn studio_btn(
    ui: &mut egui::Ui,
    pal: &Palette,
    label: &str,
    size: Vec2,
    enabled: bool,
    tone: BtnTone,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let hot = enabled && (resp.hovered() || resp.is_pointer_button_down_on());
    let (fill, fg, border) = if !enabled {
        (pal.input_disabled_bg, pal.text_dim.gamma_multiply(0.55), pal.divider.gamma_multiply(0.6))
    } else {
        match tone {
            BtnTone::Primary => (
                if resp.is_pointer_button_down_on() {
                    pal.accent.gamma_multiply(0.85)
                } else if hot {
                    pal.accent.gamma_multiply(1.08)
                } else {
                    pal.accent
                },
                pal.accent_fg,
                pal.accent,
            ),
            BtnTone::Danger => (
                if hot { pal.danger.gamma_multiply(0.24) } else { pal.btn_bg },
                pal.danger,
                if hot { pal.danger } else { pal.graph_border },
            ),
            BtnTone::Normal => (
                if hot { pal.btn_hover } else { pal.btn_bg },
                pal.text,
                pal.graph_border,
            ),
        }
    };
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(3), fill);
    p.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, border), StrokeKind::Inside);
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(UI_FONT),
        fg,
    );
    if hot {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

fn paint_x_axis_ticks(painter: &egui::Painter, pal: &Palette, plot: Rect, tick_rect: Rect) {
    for c in 0..=GRAPH_GRID_COLS {
        let t = c as f32 / GRAPH_GRID_COLS as f32;
        let x = plot.min.x + t * plot.width();
        let major = c % 2 == 0;
        let tick_h = if major { 4.0 } else { 2.5 };
        painter.line_segment(
            [Pos2::new(x, tick_rect.min.y), Pos2::new(x, tick_rect.min.y + tick_h)],
            Stroke::new(1.0, if major { pal.text_dim } else { pal.grid_major }),
        );
        if major {
            let align = if c == 0 {
                egui::Align2::LEFT_TOP
            } else if c == GRAPH_GRID_COLS {
                egui::Align2::RIGHT_TOP
            } else {
                egui::Align2::CENTER_TOP
            };
            painter.text(
                Pos2::new(x, tick_rect.min.y + 4.5),
                align,
                fmt_num(t as f64),
                FontId::proportional(10.5),
                pal.text_dim,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kp(t: f32, v: f32, e: f32) -> NumberSequenceKeypoint {
        NumberSequenceKeypoint::new(t, v, e)
    }

    fn make_editor(class: &str, prop: &str, kps: Vec<NumberSequenceKeypoint>, def: Vec<NumberSequenceKeypoint>) -> NumberSequenceEditor {
        NumberSequenceEditor::new(
            vec![Ref::new()],
            class.to_string(),
            class.to_string(),
            prop.to_string(),
            &NumberSequence { keypoints: kps },
            NumberSequence { keypoints: def },
            0,
            1,
        )
    }

    #[test]
    fn per_property_bounds_and_auto_expansion() {
        let tr = NumberSequenceBounds::for_property("ParticleEmitter", "Transparency");
        assert_eq!((tr.hard_min, tr.hard_max, tr.default_min, tr.default_max), (Some(0.0), Some(1.0), 0.0, 1.0));
        assert_eq!(tr.clamp_value(-0.5), 0.0);
        assert_eq!(tr.clamp_value(2.5), 1.0);

        let sz = NumberSequenceBounds::for_property("ParticleEmitter", "Size");
        assert_eq!((sz.hard_min, sz.hard_max, sz.default_min, sz.default_max), (Some(0.0), None, 0.0, 10.0));
        assert_eq!(sz.clamp_value(-2.0), 0.0);
        assert_eq!(sz.clamp_value(25.0), 25.0);

        let sq = NumberSequenceBounds::for_property("ParticleEmitter", "Squash");
        assert_eq!((sq.hard_min, sq.hard_max, sq.default_min, sq.default_max), (None, None, -3.0, 3.0));
        assert_eq!(sq.clamp_value(-5.0), -5.0);

        let ws = NumberSequenceBounds::for_property("Trail", "WidthScale");
        assert_eq!((ws.hard_min, ws.hard_max, ws.default_min, ws.default_max), (Some(0.0), None, 0.0, 1.0));

        // Generic fallback auto-expands to fit value ± envelope.
        let gen = NumberSequenceBounds::for_property("CustomEffect", "Intensity");
        assert_eq!((gen.hard_min, gen.hard_max, gen.default_min, gen.default_max), (None, None, 0.0, 1.0));
        let (lo, hi) = gen.fit_range(&[kp(0.0, -2.0, 1.5), kp(1.0, 4.0, 2.0)]);
        assert!((lo - -3.5).abs() < 1e-5);
        assert!((hi - 6.0).abs() < 1e-5);

        // Size expands upward for value + envelope, stays clamped at hard_min 0.0.
        let (slo, shi) = sz.fit_range(&[kp(0.0, 1.0, 3.0), kp(1.0, 12.0, 4.0)]);
        assert!((slo - 0.0).abs() < 1e-5);
        assert!((shi - 16.0).abs() < 1e-5);
    }

    #[test]
    fn keypoint_insertion_sorting_and_20_cap() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Squash",
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
        );
        assert_eq!(ed.title, "ParticleEmitter \"ParticleEmitter\" Squash");
        assert_eq!(ed.keypoints.len(), 2);

        // Insert out of order -> stays sorted by time.
        let i1 = ed.insert_keypoint(0.7, 1.5).unwrap();
        assert_eq!(i1, 1);
        let i2 = ed.insert_keypoint(0.25, -1.0).unwrap();
        assert_eq!(i2, 1);
        assert_eq!(ed.selected, 1);
        let times: Vec<f32> = ed.keypoints.iter().map(|k| k.time).collect();
        assert_eq!(times, vec![0.0, 0.25, 0.7, 1.0]);

        // Fill up to 20 keypoints, then verify 21st is rejected.
        for n in 0..16 {
            let t = 0.05 + n as f32 * 0.05;
            assert!(ed.insert_keypoint(t, 0.5).is_some());
        }
        assert_eq!(ed.keypoints.len(), MAX_KEYPOINTS);
        assert!(ed.insert_keypoint(0.5, 0.5).is_none());
        for w in ed.keypoints.windows(2) {
            assert!(w[0].time <= w[1].time);
        }
    }

    #[test]
    fn endpoint_locking_and_neighbor_clamping() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Size",
            vec![kp(0.0, 1.0, 0.0), kp(0.3, 2.0, 0.0), kp(0.7, 3.0, 0.0), kp(1.0, 4.0, 0.0)],
            vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)],
        );

        // First endpoint locked at t=0.0, value clamped to hard_min 0.0.
        ed.move_keypoint(0, 0.4, -5.0);
        assert_eq!(ed.keypoints[0].time, 0.0);
        assert_eq!(ed.keypoints[0].value, 0.0);

        // Last endpoint locked at t=1.0.
        let last = ed.keypoints.len() - 1;
        ed.move_keypoint(last, 0.6, 8.0);
        assert_eq!(ed.keypoints[last].time, 1.0);
        assert_eq!(ed.keypoints[last].value, 8.0);

        // Endpoint set_keypoint_time is rejected.
        assert!(!ed.set_keypoint_time(0, 0.2));
        assert!(!ed.set_keypoint_time(last, 0.8));

        // Interior drag clamped between neighbors (0.0 ..= 0.7).
        ed.move_keypoint(1, 0.95, 5.0);
        assert!((ed.keypoints[1].time - 0.7).abs() < 1e-6);
        assert!((ed.keypoints[1].value - 5.0).abs() < 1e-6);

        // Interior text-field time edit re-sorts and tracks selection.
        ed.selected = 2;
        assert!(ed.set_keypoint_time(2, 0.2));
        assert_eq!(ed.selected, 1);
        assert!((ed.keypoints[1].time - 0.2).abs() < 1e-6);
        assert!((ed.keypoints[2].time - 0.7).abs() < 1e-6);
    }

    #[test]
    fn deletion_rules_protect_endpoints() {
        let mut ed = make_editor(
            "Trail",
            "WidthScale",
            vec![kp(0.0, 1.0, 0.0), kp(0.5, 0.5, 0.0), kp(1.0, 0.0, 0.0)],
            vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)],
        );
        // First endpoint cannot be deleted.
        ed.selected = 0;
        assert!(!ed.can_delete_selected());
        assert!(!ed.delete_selected());

        // Last endpoint cannot be deleted.
        ed.selected = 2;
        assert!(!ed.can_delete_selected());
        assert!(!ed.delete_selected());

        // Interior keypoint CAN be deleted.
        ed.selected = 1;
        assert!(ed.can_delete_selected());
        assert!(ed.delete_selected());
        assert_eq!(ed.keypoints.len(), 2);

        // With only 2 keypoints left, nothing can be deleted.
        assert!(!ed.can_delete_selected());
        assert!(!ed.delete_selected());
    }

    #[test]
    fn envelope_clamping_respects_hard_bounds() {
        let mut tr = make_editor(
            "ParticleEmitter",
            "Transparency",
            vec![kp(0.0, 0.5, 0.0), kp(1.0, 0.2, 0.0)],
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
        );
        // Negative envelope clamps to 0.
        tr.set_keypoint_envelope(0, 0.3, false);
        assert!((tr.keypoints[0].envelope - 0.3).abs() < 1e-6);
        tr.set_keypoint_envelope(0, -1.0, false);
        assert_eq!(tr.keypoints[0].envelope, 0.0);

        // At value=0.5 with hard bounds 0..=1, envelope clamps to 0.5.
        tr.set_keypoint_envelope(0, 2.0, false);
        assert!((tr.keypoints[0].envelope - 0.5).abs() < 1e-6);

        // At value=0.2 with hard bounds 0..=1, envelope clamps to 0.8.
        tr.set_keypoint_envelope(1, 5.0, false);
        assert!((tr.keypoints[1].envelope - 0.8).abs() < 1e-6);

        // Unbounded Squash allows arbitrary non-negative envelope and auto-expands Y range.
        let mut sq = make_editor(
            "ParticleEmitter",
            "Squash",
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
        );
        sq.set_keypoint_envelope(0, 5.0, true);
        assert!((sq.keypoints[0].envelope - 5.0).abs() < 1e-6);
        assert!(sq.y_min <= -5.0 && sq.y_max >= 5.0);
    }

    #[test]
    fn reset_restores_default_sequence_and_range() {
        let def = vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)];
        let mut ed = make_editor(
            "ParticleEmitter",
            "Size",
            vec![kp(0.0, 2.0, 0.5), kp(0.5, 18.0, 2.0), kp(1.0, 0.0, 0.0)],
            def.clone(),
        );
        assert!(ed.y_max >= 20.0);
        ed.selected = 1;

        ed.reset();
        assert_eq!(ed.keypoints, def);
        assert_eq!(ed.selected, 0);
        assert!((ed.y_min - 0.0).abs() < 1e-6);
        assert!((ed.y_max - 10.0).abs() < 1e-6);
    }

    #[test]
    fn y_range_inputs_respect_hard_bounds_and_order() {
        let mut tr = make_editor(
            "Beam",
            "Transparency",
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 1.0, 0.0)],
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
        );
        assert!(tr.set_y_min(0.2));
        assert!((tr.y_min - 0.2).abs() < 1e-6);
        // Setting y_max above hard_max clamps to 1.0.
        assert!(tr.set_y_max(5.0));
        assert!((tr.y_max - 1.0).abs() < 1e-6);
        // Setting y_min >= y_max is rejected.
        assert!(!tr.set_y_min(1.0));
        assert!(!tr.set_y_max(0.2));
    }

    #[test]
    fn sync_from_external_updates_keypoints_selection_and_range() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Size",
            vec![kp(0.0, 1.0, 0.0), kp(0.5, 2.0, 0.0), kp(1.0, 3.0, 0.0)],
            vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)],
        );
        ed.selected = 2;
        ed.sync_from_external(&NumberSequence {
            keypoints: vec![kp(0.0, 1.0, 0.0), kp(1.0, 15.0, 3.0)],
        });
        assert_eq!(ed.keypoints.len(), 2);
        assert_eq!(ed.selected, 1);
        assert!(ed.y_max >= 18.0);
    }

    #[test]
    fn headless_ui_renders_and_handles_zero_envelope_offset() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Transparency",
            vec![kp(0.0, 0.5, 0.0), kp(1.0, 0.5, 0.0)],
            vec![kp(0.0, 0.0, 0.0), kp(1.0, 0.0, 0.0)],
        );
        // Verify envelope handles have a minimum visual/grab offset when envelope == 0.
        let canvas = Rect::from_min_size(Pos2::new(100.0, 100.0), Vec2::new(400.0, 200.0));
        let plot = Rect::from_min_max(canvas.min + GRAPH_PAD, canvas.max - GRAPH_PAD);
        let cy = ed.value_to_y(plot, 0.5);
        let (top, bot) = ed.selected_env_handles(canvas, plot);
        let (top_pos, _) = top.expect("top envelope handle at value 0.5");
        let (bot_pos, _) = bot.expect("bottom envelope handle at value 0.5");
        assert!(cy - top_pos.y >= MIN_ENV_HANDLE_PX - 0.1);
        assert!(bot_pos.y - cy >= MIN_ENV_HANDLE_PX - 0.1);
        assert!(matches!(
            ed.hit_test_env_handle(canvas, plot, top_pos),
            Some(DragKind::EnvelopeTop { idx: 0, .. })
        ));
        assert!(matches!(
            ed.hit_test_env_handle(canvas, plot, bot_pos),
            Some(DragKind::EnvelopeBottom { idx: 0, .. })
        ));

        // Verify headless egui frame renders cleanly without panicking.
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

    #[test]
    fn window_size_stays_stable_across_frames() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Size",
            vec![kp(0.0, 7.0, 0.0), kp(1.0, 7.0, 0.0)],
            vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)],
        );
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let win_id = egui::Id::new("number_sequence_editor");
        let mut sizes = Vec::new();
        for frame in 1..=20u64 {
            ctx.run_ui(raw.clone(), |_| {
                let out = ed.ui(&ctx, frame, Vec::new);
                assert!(out.open);
            })
            .textures_delta
            .clear();
            if let Some(area) = ctx.memory(|m| m.area_rect(win_id)) {
                sizes.push(area.size());
            }
        }
        assert!(sizes.len() >= 18);
        let baseline = sizes[2];
        let last = *sizes.last().unwrap();
        assert!(
            (last.x - baseline.x).abs() < 0.5 && (last.y - baseline.y).abs() < 0.5,
            "NumberSequence window drifted across frames: baseline={baseline:?}, last={last:?}"
        );
    }

    #[test]
    fn midpoint_insert_interpolates_and_respects_cap() {
        let mut ed = make_editor(
            "ParticleEmitter",
            "Size",
            vec![kp(0.0, 2.0, 0.0), kp(1.0, 8.0, 0.0)],
            vec![kp(0.0, 1.0, 0.0), kp(1.0, 1.0, 0.0)],
        );
        ed.selected = 0;
        let idx = ed.insert_midpoint_keypoint().expect("midpoint inserted");
        assert_eq!(idx, 1);
        assert!((ed.keypoints[1].time - 0.5).abs() < 1e-5);
        assert!((ed.keypoints[1].value - 5.0).abs() < 1e-5);
        while ed.keypoints.len() < MAX_KEYPOINTS {
            assert!(ed.insert_midpoint_keypoint().is_some());
        }
        assert!(ed.insert_midpoint_keypoint().is_none());
    }
}
