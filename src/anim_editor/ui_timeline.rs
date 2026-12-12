//! Timeline ruler, tick-interval math, scrubber, scale controls, and
//! horizontal `ZoomBar` derived from `Components/TimelineContainer`,
//! `Components/Timeline/*`, `Components/ScaleControls/*`, and
//! `Components/ZoomBar`.

use egui::{Align2, CornerRadius, CursorIcon, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use crate::anim_editor::constants::{
    DEFAULT_KEYFRAME_NAME, LENGTH_PADDING, MAX_ANIMATION_LENGTH, MIN_TIMELINE_RANGE, NUM_TICKS,
    SCALE_CONTROLS_PADDING, SCALE_HANDLE_BAR_WIDTH, SCALE_HANDLE_HIT_WIDTH, SCROLL_BAR_PADDING,
    SCROLL_BAR_SIZE, SNAP_TO_KEYFRAME_THRESHOLD, TICK_FREQUENCY, TICK_SPACING, TIME_TAG_SIZE,
    TRACK_PADDING_LARGE, TRACK_PADDING_MEDIUM, TRACK_PADDING_SMALL,
};

/// Minimum visible timeline span in ticks when zoomed all the way in
/// (`24` ticks = `0.01s` at `2400` ticks/s, enabling fine sub-frame editing).
pub const MIN_VISIBLE_TICKS: f64 = 24.0;

/// Compact height for the timeline ruler strip (px).
pub const TIMELINE_RULER_HEIGHT: f32 = 22.0;

/// Touch-friendly height for the timeline ruler strip (dp) so fingers scrubbing
/// the playhead don't slip into the dopesheet marquee area.
pub const TIMELINE_RULER_TOUCH_HEIGHT: f32 = 36.0;

pub use crate::anim_editor::ui_main::ANIM_TIMELINE_NO_SCROLL_RECT_KEY;

/// Active timeline ruler height for the current input mode.
pub fn timeline_ruler_height() -> f32 {
    if rustudio_core::rustudio_settings::touch_device()
        || rustudio_core::rustudio_settings::mobile_ui()
    {
        TIMELINE_RULER_TOUCH_HEIGHT
    } else {
        TIMELINE_RULER_HEIGHT
    }
}

/// Returns the padded timeline length in ticks for `state`.
pub fn padded_timeline_length(state: &EditorState) -> f64 {
    let anim_start = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.start_tick)
        .unwrap_or(0);
    let anim_end = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.end_tick)
        .unwrap_or(0)
        .max(state.playback.editing_length)
        .max(MIN_TIMELINE_RANGE);
    let length = (anim_end - anim_start).max(1) as f64;
    (length * (LENGTH_PADDING as f64)).min(MAX_ANIMATION_LENGTH as f64)
}

/// Minimum fraction of the padded timeline that can be visible at maximum zoom.
pub fn min_visible_frac(state: &EditorState) -> f64 {
    let padded_len = padded_timeline_length(state).max(1.0);
    (MIN_VISIBLE_TICKS / padded_len).clamp(1e-6, 0.5)
}

/// Dynamic (exponential / multiplicative) cursor-anchored horizontal zoom.
///
/// Each wheel notch scales the currently visible tick span by a consistent
/// proportional factor (rather than adding a fixed linear step to
/// `horizontal_zoom`), so zooming slows smoothly into sub-frame detail at deep
/// zoom levels while remaining brisk when zoomed out.
pub fn apply_horizontal_wheel_zoom(state: &mut EditorState, scroll_y: f32, rel_x: f32) {
    if scroll_y.abs() < 0.01 {
        return;
    }
    let min_vis = min_visible_frac(state);
    let max_zoom = (1.0 - min_vis).max(0.0);

    let old_zoom = (state.curve_editor.view.horizontal_zoom as f64).clamp(0.0, max_zoom);
    let old_vis = (1.0 - old_zoom).clamp(min_vis, 1.0);
    let old_scroll = (state.curve_editor.view.horizontal_scroll as f64).clamp(0.0, 1.0);
    let old_start = old_scroll * (1.0 - old_vis);
    let rx = (rel_x as f64).clamp(0.0, 1.0);
    let anchor_norm = old_start + rx * old_vis;

    // Positive scroll_y zooms in (shrinks visible fraction); negative zooms out.
    let zoom_factor = (-(scroll_y as f64) * 0.005).clamp(-1.2, 1.2).exp();
    let new_vis = (old_vis * zoom_factor).clamp(min_vis, 1.0);
    let new_zoom = (1.0 - new_vis).clamp(0.0, max_zoom);
    let new_start = (anchor_norm - rx * new_vis).clamp(0.0, new_zoom);
    let new_scroll = if new_zoom > 1e-7 {
        (new_start / new_zoom).clamp(0.0, 1.0)
    } else {
        0.0
    };

    state.curve_editor.view.horizontal_zoom = new_zoom as f32;
    state.curve_editor.view.horizontal_scroll = new_scroll as f32;
}

/// Pixel-accurate horizontal pan for middle-mouse dragging at any zoom level.
pub fn apply_horizontal_pan(state: &mut EditorState, dx_px: f32, usable_width_px: f32) {
    if dx_px.abs() <= 0.0 {
        return;
    }
    let min_vis = min_visible_frac(state);
    let zoom = (state.curve_editor.view.horizontal_zoom as f64).clamp(0.0, 1.0 - min_vis);
    if zoom <= 1e-7 {
        return;
    }
    let vis = (1.0 - zoom).max(min_vis);
    let scroll_delta = (-dx_px as f64 / usable_width_px.max(1.0) as f64) * (vis / zoom);
    state.curve_editor.view.horizontal_scroll =
        ((state.curve_editor.view.horizontal_scroll as f64) + scroll_delta).clamp(0.0, 1.0) as f32;
}
use crate::anim_editor::model::{nearest_frame, nearest_tick, Tick};
use crate::anim_editor::playback::{format_time, set_playhead};
use crate::anim_editor::state::{
    selection_bounds, ActiveDialog, DragMode, EditorMode, EditorState, SnapMode, TimelineUnit,
};
use crate::anim_editor::theme::AceTheme;

/// Coordinate-mapping geometry for the timeline and dopesheet horizontal axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineMetrics {
    pub rect: Rect,
    pub start_tick: Tick,
    pub end_tick: Tick,
    pub left_pad: f32,
    pub right_pad: f32,
}

impl TimelineMetrics {
    /// Exact `TrackEditor:getTrackPadding`: returns total horizontal padding
    /// (`72`, `84`, or `96` px) based on maximum frame count.
    pub fn dynamic_padding(max_frames: f32) -> f32 {
        if max_frames < 100.0 {
            TRACK_PADDING_SMALL
        } else if max_frames < 1000.0 {
            TRACK_PADDING_MEDIUM
        } else {
            TRACK_PADDING_LARGE
        }
    }

    /// Computes visible tick range and dynamic padding from `EditorState`
    /// matching `TrackUtils.getZoomRange` and `TrackEditor:getTrackPadding`.
    pub fn from_state(rect: Rect, state: &EditorState) -> Self {
        let anim_start = state
            .animation_data
            .as_ref()
            .map(|d| d.metadata.start_tick)
            .unwrap_or(0);
        let anim_end = state
            .animation_data
            .as_ref()
            .map(|d| d.metadata.end_tick)
            .unwrap_or(0)
            .max(state.playback.editing_length)
            .max(MIN_TIMELINE_RANGE);

        let length = (anim_end - anim_start).max(1) as f64;
        let padded_len = (length * (LENGTH_PADDING as f64)).min(MAX_ANIMATION_LENGTH as f64);

        let min_vis = (MIN_VISIBLE_TICKS / padded_len.max(1.0)).clamp(1e-6, 0.5);
        let zoom = (state.curve_editor.view.horizontal_zoom as f64).clamp(0.0, 1.0 - min_vis);
        let scroll = (state.curve_editor.view.horizontal_scroll as f64).clamp(0.0, 1.0);

        let visible_range = (padded_len * (1.0 - zoom)).max(1.0);
        let range_start = (anim_start as f64) + (padded_len - visible_range) * scroll;
        let range_end = range_start + visible_range;

        let fps = state.frame_rate.max(1) as f32;
        let max_frames = (anim_end as f32) * fps / (TICK_FREQUENCY as f32);
        let total_pad = Self::dynamic_padding(max_frames).min((rect.width() * 0.4).max(0.0));

        Self {
            rect,
            start_tick: nearest_tick(range_start),
            end_tick: nearest_tick(range_end).max(nearest_tick(range_start) + 1),
            left_pad: total_pad * 0.5,
            right_pad: total_pad * 0.5,
        }
    }

    #[inline]
    pub fn usable_left(&self) -> f32 {
        self.rect.min.x + self.left_pad
    }

    #[inline]
    pub fn usable_width(&self) -> f32 {
        (self.rect.width() - self.left_pad - self.right_pad).max(1.0)
    }

    #[inline]
    pub fn px_per_tick(&self) -> f32 {
        self.usable_width() / ((self.end_tick - self.start_tick).max(1) as f32)
    }

    /// Maps a tick to its screen X coordinate, rounded to the nearest pixel so
    /// ruler ticks, keyframe diamonds, scrubber overlay, and `x_to_tick` match.
    #[inline]
    pub fn tick_to_x(&self, tick: Tick) -> f32 {
        let span = (self.end_tick - self.start_tick).max(1) as f64;
        let dx = (((tick - self.start_tick) as f64) * (self.usable_width() as f64) / span).round();
        self.usable_left() + (dx as f32)
    }

    /// Exact `TrackUtils.getKeyframeFromPosition`.
    #[inline]
    pub fn x_to_tick(&self, x: f32) -> Tick {
        let ppt = self.px_per_tick() as f64;
        let raw = (self.start_tick as f64) + ((x - self.usable_left()) as f64) / ppt;
        nearest_tick(raw)
    }
}

/// Computes `(major_frames, minor_frames)` using the exact `10^digits` /
/// `3 * 10^digits` algorithm from `Components/TimelineContainer`,
/// clamped to `[1, 300]`.
pub fn compute_frame_intervals(
    start_tick: Tick,
    end_tick: Tick,
    width_px: f32,
    frame_rate: u32,
) -> (i32, i32) {
    let fps = frame_rate.max(1) as f64;
    let freq = TICK_FREQUENCY as f64;
    let start_frame = (start_tick as f64) * fps / freq;
    let end_frame = (end_tick as f64) * fps / freq;
    let range = (end_frame - start_frame).max(1.0);
    let width = width_px.max(1.0) as f64;

    let units_per_spacing = (TICK_SPACING as f64) * range / width;
    let mut digits: i32 = -1;
    let mut tmp = units_per_spacing;
    while tmp > 1.0 {
        digits += 1;
        tmp /= 10.0;
    }

    let base = 10f64.powi(digits);
    let (major_f, minor_f) = if units_per_spacing < 3.0 * base {
        (base, (base / (NUM_TICKS as f64)).max(1.0))
    } else {
        (3.0 * base, (3.0 * base / (NUM_TICKS as f64)).max(1.0))
    };

    let major = (major_f.round() as i32).clamp(1, 300);
    let minor = (minor_f.round() as i32).clamp(1, 300);
    (major, minor)
}

/// Exact `TimelineContainer` major & minor tick intervals in ticks.
pub fn compute_tick_intervals(
    start_tick: Tick,
    end_tick: Tick,
    width_px: f32,
    frame_rate: u32,
    _unit: TimelineUnit,
) -> (Tick, Tick) {
    let (major_f, minor_f) = compute_frame_intervals(start_tick, end_tick, width_px, frame_rate);
    let fps = frame_rate.max(1) as f64;
    let freq = TICK_FREQUENCY as f64;
    let major_t = nearest_tick((major_f as f64) * freq / fps).max(1);
    let minor_t = nearest_tick((minor_f as f64) * freq / fps).max(1);
    (major_t, minor_t)
}

/// One tick mark shared between the timeline ruler header and DopeSheet gridlines.
#[derive(Debug, Clone)]
pub struct RulerTick {
    pub tick: Tick,
    pub is_major: bool,
    pub is_whole_second: bool,
    pub label: Option<String>,
}

fn format_precise_seconds(secs: f64, decimals: usize) -> String {
    let scale = 10f64.powi(decimals as i32);
    let rounded = (secs * scale).round() / scale;
    let s = format!("{rounded:.prec$}", prec = decimals);
    if s.contains('.') {
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        s
    }
}

/// Generates adaptive major/minor timeline ticks for `metrics`, smoothly
/// subdividing into sub-frame ticks when zoomed in closely.
pub fn compute_ruler_ticks(
    metrics: &TimelineMetrics,
    frame_rate: u32,
    unit: TimelineUnit,
) -> Vec<RulerTick> {
    let fps = frame_rate.max(1);
    let freq = TICK_FREQUENCY as f64;
    let ticks_per_frame = freq / (fps as f64);
    let px_per_tick = metrics.px_per_tick() as f64;
    let px_per_frame = ticks_per_frame * px_per_tick;

    let mut out = Vec::new();
    const MAX_TICKS: usize = 2000;

    if px_per_frame >= 60.0 {
        match unit {
            TimelineUnit::Seconds => {
                // Choose nice decimal second spacing so major labels stay ~65px+ apart.
                let steps: [(f64, i32, usize); 10] = [
                    (1.0, 5, 2),
                    (0.5, 5, 2),
                    (0.2, 4, 2),
                    (0.1, 5, 2),
                    (0.05, 5, 2),
                    (0.02, 4, 3),
                    (0.01, 5, 3),
                    (0.005, 5, 3),
                    (0.002, 4, 4),
                    (0.001, 5, 4),
                ];
                let mut chosen = steps[steps.len() - 1];
                for cand in steps {
                    if cand.0 * freq * px_per_tick >= 65.0 {
                        chosen = cand;
                    } else {
                        break;
                    }
                }
                let (major_sec, subdiv, decimals) = chosen;
                let minor_sec = major_sec / (subdiv as f64);
                let start_sec = (metrics.start_tick as f64) / freq;
                let end_sec = (metrics.end_tick as f64) / freq;
                let start_idx = (start_sec / minor_sec).floor() as i64;
                let end_idx = (end_sec / minor_sec).ceil() as i64;
                for idx in start_idx..=end_idx {
                    if out.len() >= MAX_TICKS {
                        break;
                    }
                    let sec = (idx as f64) * minor_sec;
                    let tick = nearest_tick(sec * freq);
                    let is_major = idx.rem_euclid(subdiv as i64) == 0;
                    let is_whole_second = (sec - sec.round()).abs() < 1e-4;
                    let label = is_major.then(|| format_precise_seconds(sec, decimals));
                    out.push(RulerTick {
                        tick,
                        is_major,
                        is_whole_second,
                        label,
                    });
                }
                return out;
            }
            TimelineUnit::Frames | TimelineUnit::SecondsFrames => {
                // Subdivide individual frames when zoomed in deeply.
                let (subdiv, major_sub): (i32, i32) = if px_per_frame >= 320.0 {
                    (10, 2) // major every 0.2 frame, minor every 0.1 frame
                } else if px_per_frame >= 150.0 {
                    (4, 2) // major every 0.5 frame, minor every 0.25 frame
                } else {
                    (4, 4) // major every 1 frame, minor every 0.25 frame
                };
                let step_frames = 1.0 / (subdiv as f64);
                let start_f = (metrics.start_tick as f64) / ticks_per_frame;
                let end_f = (metrics.end_tick as f64) / ticks_per_frame;
                let start_idx = (start_f / step_frames).floor() as i64;
                let end_idx = (end_f / step_frames).ceil() as i64;
                for idx in start_idx..=end_idx {
                    if out.len() >= MAX_TICKS {
                        break;
                    }
                    let f = (idx as f64) * step_frames;
                    let tick = nearest_tick(f * ticks_per_frame);
                    let is_whole_frame = idx.rem_euclid(subdiv as i64) == 0;
                    let is_major = idx.rem_euclid(major_sub as i64) == 0;
                    let is_whole_second = is_whole_frame
                        && (idx / (subdiv as i64)).rem_euclid(fps as i64) == 0;
                    let label = if !is_major {
                        None
                    } else if is_whole_frame {
                        Some(format_time(tick, fps, unit))
                    } else {
                        match unit {
                            TimelineUnit::Frames => Some(format_precise_seconds(f, 1)),
                            TimelineUnit::SecondsFrames => {
                                let whole_f = f.floor() as i32;
                                let frac = ((f - whole_f as f64) * 10.0).round() as i32;
                                let fps_i = fps as i32;
                                let sec = whole_f.div_euclid(fps_i);
                                let rem = whole_f.rem_euclid(fps_i);
                                Some(format!("{sec}:{rem:02}.{frac}"))
                            }
                            TimelineUnit::Seconds => Some(format_time(tick, fps, unit)),
                        }
                    };
                    out.push(RulerTick {
                        tick,
                        is_major,
                        is_whole_second,
                        label,
                    });
                }
                return out;
            }
        }
    }

    // Standard zoom: Studio-matched integer frame intervals.
    let (major_frames, minor_frames) = compute_frame_intervals(
        metrics.start_tick,
        metrics.end_tick,
        metrics.usable_width(),
        fps,
    );
    let start_frame = ((metrics.start_tick as f64) * (fps as f64) / freq).floor() as i32;
    let end_frame = ((metrics.end_tick as f64) * (fps as f64) / freq).ceil() as i32;
    let first_frame = if start_frame > 0 && start_frame % minor_frames != 0 {
        start_frame + (minor_frames - (start_frame % minor_frames))
    } else {
        start_frame
    };

    let mut frame = first_frame;
    while frame <= end_frame && out.len() < MAX_TICKS {
        let tick = nearest_tick((frame as f64) * freq / (fps as f64));
        let is_major = frame.rem_euclid(major_frames) == 0;
        let is_whole_second = frame.rem_euclid(fps as i32) == 0;
        let label = is_major.then(|| format_time(tick, fps, unit));
        out.push(RulerTick {
            tick,
            is_major,
            is_whole_second,
            label,
        });
        frame += minor_frames;
    }
    out
}

/// Renders the timeline ruler header (`TIMELINE_RULER_HEIGHT`), major/minor ticks,
/// time labels, named keyframe flags, Ctrl+Wheel zooming, and click/drag scrubbing.
///
/// Returns `true` if the playhead changed.
pub fn show_timeline_header(
    ui: &mut egui::Ui,
    state: &mut EditorState,
    metrics: &TimelineMetrics,
    theme: &AceTheme,
) -> bool {
    let rect = metrics.rect;
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return false;
    }
    let resp = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter().with_clip_rect(rect);

    // Ctrl+Wheel dynamic horizontal zoom directly over the timeline ruler
    if resp.hovered() {
        let (scroll_y, ctrl_held, pointer_pos) = ui.input(|i| {
            (
                i.smooth_scroll_delta.y,
                i.modifiers.ctrl || i.modifiers.command,
                i.pointer.hover_pos(),
            )
        });
        if ctrl_held && scroll_y.abs() > 0.01 {
            let rel_x = pointer_pos
                .map(|p| ((p.x - metrics.usable_left()) / metrics.usable_width()).clamp(0.0, 1.0))
                .unwrap_or(0.5);
            apply_horizontal_wheel_zoom(state, scroll_y, rel_x);
        }
    }

    // Background
    painter.rect_filled(rect, CornerRadius::ZERO, theme.timeline_bg);

    // Active animation bar [0, anim_end]
    let anim_end = state
        .animation_data
        .as_ref()
        .map(|d| d.metadata.end_tick)
        .unwrap_or(0);
    let (rx_min, rx_max) = (rect.min.x.min(rect.max.x), rect.min.x.max(rect.max.x));
    let bar_left = metrics.tick_to_x(0).clamp(rx_min, rx_max);
    let bar_right = metrics.tick_to_x(anim_end).clamp(rx_min, rx_max);
    if bar_right > bar_left {
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(bar_left, rect.min.y),
                Pos2::new(bar_right, rect.max.y),
            ),
            CornerRadius::ZERO,
            theme.timeline_bar,
        );
    }

    // 2px boundary bars at tick 0 and anim_end
    for bound_tick in [0, anim_end] {
        if bound_tick >= metrics.start_tick && bound_tick <= metrics.end_tick {
            let bx = metrics.tick_to_x(bound_tick);
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(bx - 1.0, rect.min.y),
                    Vec2::new(2.0, rect.height()),
                ),
                CornerRadius::ZERO,
                theme.timeline_dimmed,
            );
        }
    }

    // Adaptive major & minor ticks (including sub-frame detail at deep zoom)
    let fps = state.frame_rate.max(1);
    let unit = state.settings.timeline_unit;
    let ruler_ticks = compute_ruler_ticks(metrics, fps, unit);
    let major_h = (rect.height() * 0.45).clamp(6.0, 12.0);
    let minor_h = (rect.height() * 0.22).clamp(3.0, 6.0);

    for rt in &ruler_ticks {
        let x = metrics.tick_to_x(rt.tick);
        let tick_h = if rt.is_major { major_h } else { minor_h };
        let tick_top = rect.max.y - tick_h;

        painter.line_segment(
            [Pos2::new(x, tick_top), Pos2::new(x, rect.max.y)],
            Stroke::new(1.0, theme.timeline_line),
        );

        if let Some(label) = &rt.label {
            painter.text(
                Pos2::new(x + 4.0, rect.min.y + 2.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(theme.font_size_timeline - 2.0),
                theme.timeline_text,
            );
        }
    }

    // Named keyframe flags
    if let Some(anim) = state.animation_data.as_ref() {
        for (&tick, name) in &anim.events.named_keyframes {
            if tick < metrics.start_tick || tick > metrics.end_tick {
                continue;
            }
            let x = metrics.tick_to_x(tick);
            let flag = vec![
                Pos2::new(x, rect.max.y - 9.0),
                Pos2::new(x + 6.0, rect.max.y - 6.0),
                Pos2::new(x, rect.max.y - 3.0),
            ];
            painter.add(egui::Shape::convex_polygon(
                flag,
                theme.accent,
                Stroke::NONE,
            ));
            let flag_rect =
                Rect::from_center_size(Pos2::new(x + 2.0, rect.max.y - 6.0), Vec2::new(10.0, 10.0));
            ui.interact(flag_rect, ui.id().with(("named_kf", tick)), Sense::hover())
                .on_hover_text(name);
        }
    }

    // Bottom separator
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, theme.border),
    );

    // Click / drag scrubbing (including immediate frame-1 press-down so touch
    // taps and drags seek the playhead without skipping).
    let mut playhead_changed = false;
    let primary_press_on_ruler =
        resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_down());
    if (resp.clicked() || resp.dragged() || primary_press_on_ruler)
        && !ui.input(|i| i.pointer.secondary_down())
    {
        if let Some(pos) = resp.interact_pointer_pos() {
            let raw = metrics
                .x_to_tick(pos.x)
                .clamp(metrics.start_tick, metrics.end_tick);
            let snapped = snap_scrubber_tick(state, raw, metrics);
            if snapped != state.playback.playhead {
                if let Some(p) = &mut state.event_preview {
                    p.scrub(state.playback.playhead, snapped);
                }
                set_playhead(state, snapped);
                playhead_changed = true;
            }
        }
    }

    // Right-click context menu: Rename Keyframe
    resp.context_menu(|ui| {
        let click_tick = ui
            .input(|i| i.pointer.interact_pos())
            .map(|p| nearest_frame(metrics.x_to_tick(p.x), fps))
            .unwrap_or(state.playback.playhead);
        if ui.button("Rename Keyframe...").clicked() {
            let existing = state
                .animation_data
                .as_ref()
                .and_then(|d| d.events.named_keyframes.get(&click_tick))
                .cloned()
                .unwrap_or_else(|| DEFAULT_KEYFRAME_NAME.to_string());
            state.active_dialog = ActiveDialog::RenameKeyframe {
                tick: click_tick,
                name: existing,
            };
            ui.close();
        }
    });

    playhead_changed
}

/// Applies `SnapMode` (`Keyframes` within 30px, `Frames`, or `None`) for
/// timeline scrubbing (`Thunks/SnapToNearestKeyframe`).
fn snap_scrubber_tick(state: &EditorState, raw_tick: Tick, metrics: &TimelineMetrics) -> Tick {
    let fps = state.frame_rate.max(1);
    match state.settings.snap_mode {
        SnapMode::None => raw_tick,
        SnapMode::Frames => nearest_frame(raw_tick, fps),
        SnapMode::Keyframes => {
            if let Some(anim) = state.animation_data.as_ref() {
                let target_x = metrics.tick_to_x(raw_tick);
                let mut best_tick: Option<Tick> = None;
                let mut best_dist = i32::MAX;

                let mut consider_tick = |t: Tick| {
                    let d = (t - raw_tick).abs();
                    if d < best_dist {
                        best_dist = d;
                        best_tick = Some(t);
                    }
                };

                if state.editor_mode == EditorMode::Curves && !state.selected_tracks.is_empty() {
                    for path in &state.selected_tracks {
                        if let Some(track) = anim.get_track("Root", path) {
                            let mut ticks = std::collections::BTreeSet::new();
                            track.collect_ticks(&mut ticks);
                            for t in ticks {
                                consider_tick(t);
                            }
                        }
                    }
                } else {
                    for t in anim.get_summary_ticks() {
                        consider_tick(t);
                    }
                }

                if let Some(closest) = best_tick {
                    let frame_ticks = (TICK_FREQUENCY / fps as i32).max(1);
                    let frame_px = (metrics.tick_to_x(metrics.start_tick + frame_ticks)
                        - metrics.tick_to_x(metrics.start_tick))
                    .abs();
                    let threshold = SNAP_TO_KEYFRAME_THRESHOLD.min((frame_px * 0.4).max(3.0));
                    if closest >= metrics.start_tick
                        && closest <= metrics.end_tick
                        && (metrics.tick_to_x(closest) - target_x).abs() < threshold
                    {
                        return closest;
                    }
                }
            }
            nearest_frame(raw_tick, fps)
        }
    }
}

/// Paints the scrubber head pentagon/triangle and full-height vertical line
/// (`Components/Timeline/Scrubber`).
pub fn paint_scrubber(
    painter: &egui::Painter,
    full_rect: Rect,
    metrics: &TimelineMetrics,
    playhead: Tick,
    theme: &AceTheme,
) {
    if playhead < metrics.start_tick || playhead > metrics.end_tick {
        return;
    }
    let x = metrics.tick_to_x(playhead);
    if x < full_rect.min.x || x > full_rect.max.x {
        return;
    }

    let top = full_rect.min.y;
    let head_pts = vec![
        Pos2::new(x - 5.0, top),
        Pos2::new(x + 5.0, top),
        Pos2::new(x + 5.0, top + 6.0),
        Pos2::new(x, top + 11.0),
        Pos2::new(x - 5.0, top + 6.0),
    ];
    painter.add(egui::Shape::convex_polygon(
        head_pts,
        theme.scrubber,
        Stroke::NONE,
    ));

    painter.line_segment(
        [Pos2::new(x, top + 10.0), Pos2::new(x, full_rect.max.y)],
        Stroke::new(1.0, theme.scrubber),
    );
}

/// Renders `ScaleControls` (`Components/ScaleControls/*`) when >= 2
/// distinct ticks are selected.
pub fn show_scale_controls(
    ui: &mut egui::Ui,
    state: &mut EditorState,
    metrics: &TimelineMetrics,
    theme: &AceTheme,
    top_y: f32,
    bottom_y: f32,
) {
    if state.curve_editor.is_dragging_marquee {
        return;
    }
    let Some((earliest, latest)) = selection_bounds(&state.selected_keyframes) else {
        return;
    };
    if earliest >= latest {
        return;
    }

    let left_x = metrics.tick_to_x(earliest) - SCALE_CONTROLS_PADDING;
    let right_x = metrics.tick_to_x(latest) + SCALE_CONTROLS_PADDING;
    let height = (bottom_y - top_y).max(1.0);

    let painter = ui.painter();
    let main_color = theme.scale_controls_main;

    // Top and bottom bracket lines connecting left and right handles
    painter.line_segment(
        [Pos2::new(left_x, top_y), Pos2::new(right_x, top_y)],
        Stroke::new(1.0, main_color),
    );
    painter.line_segment(
        [Pos2::new(left_x, bottom_y), Pos2::new(right_x, bottom_y)],
        Stroke::new(1.0, main_color),
    );

    let mut is_dragging = false;

    // Left handle (pivots on `latest`) and Right handle (pivots on `earliest`)
    for (is_left, hx, pivot_tick) in [(true, left_x, latest), (false, right_x, earliest)] {
        let hit_rect = Rect::from_min_size(
            Pos2::new(hx - SCALE_HANDLE_HIT_WIDTH * 0.5, top_y),
            Vec2::new(SCALE_HANDLE_HIT_WIDTH, height),
        );
        let bar_rect = Rect::from_min_size(
            Pos2::new(hx - SCALE_HANDLE_BAR_WIDTH * 0.5, top_y),
            Vec2::new(SCALE_HANDLE_BAR_WIDTH, height),
        );
        painter.rect_filled(bar_rect, CornerRadius::ZERO, main_color);

        let resp = ui
            .interact(
                hit_rect,
                ui.id()
                    .with(if is_left { "scale_left" } else { "scale_right" }),
                Sense::drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeHorizontal);

        if resp.drag_started() {
            crate::anim_editor::ops::begin_keyframe_drag(
                state,
                pivot_tick,
                None,
                DragMode::Keyframe,
            );
        }
        if resp.dragged() {
            is_dragging = true;
            if let Some(pos) = resp.interact_pointer_pos() {
                let raw_tick = metrics.x_to_tick(pos.x);
                let snapped = if state.settings.snap_mode != SnapMode::None {
                    nearest_frame(raw_tick, state.frame_rate.max(1))
                } else {
                    raw_tick
                };
                crate::anim_editor::ops::update_keyframe_scale(state, snapped);
            }
        }
        if resp.drag_stopped() {
            crate::anim_editor::ops::end_drag(state, true);
        }
    }

    // TimeTag pills rendered while dragging
    if is_dragging {
        let fps = state.frame_rate.max(1);
        let unit = state.settings.timeline_unit;
        for (hx, tick) in [(left_x, earliest), (right_x, latest)] {
            let tag_rect = Rect::from_min_size(
                Pos2::new(hx - TIME_TAG_SIZE.0 * 0.5, top_y - TIME_TAG_SIZE.1 - 2.0),
                Vec2::new(TIME_TAG_SIZE.0, TIME_TAG_SIZE.1),
            );
            painter.rect_filled(tag_rect, CornerRadius::same(2), main_color);
            painter.text(
                tag_rect.center(),
                Align2::CENTER_CENTER,
                format_time(tick, fps, unit),
                FontId::proportional(theme.font_size_timeline - 2.0),
                theme.scale_controls_text,
            );
        }
    }
}

/// Renders the horizontal `ZoomBar` (`Components/ZoomBar`), mapping
/// `[min_val, max_val] ⊆ [0, 1]` <-> `(horizontal_scroll, horizontal_zoom)`.
pub fn show_zoom_bar(ui: &mut egui::Ui, state: &mut EditorState, theme: &AceTheme) {
    let width = ui.available_width().max(SCROLL_BAR_SIZE * 5.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, SCROLL_BAR_SIZE), Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(rect, CornerRadius::ZERO, theme.scrollbar_bg);
    painter.line_segment(
        [rect.left_top(), rect.right_top()],
        Stroke::new(1.0, theme.border),
    );

    let min_bar = min_visible_frac(state) as f32;
    let scroll = state.curve_editor.view.horizontal_scroll.clamp(0.0, 1.0);
    let zoom = state
        .curve_editor
        .view
        .horizontal_zoom
        .clamp(0.0, (1.0 - min_bar).max(0.0));
    let mut min_val = (scroll * zoom).clamp(0.0, 1.0);
    let mut max_val = ((1.0 - zoom) + scroll * zoom).clamp(min_val, 1.0);
    let mut changed = false;

    // Outer left/right arrow buttons
    let left_arrow_rect = Rect::from_min_size(rect.min, Vec2::splat(SCROLL_BAR_SIZE));
    let right_arrow_rect = Rect::from_min_size(
        Pos2::new(rect.max.x - SCROLL_BAR_SIZE, rect.min.y),
        Vec2::splat(SCROLL_BAR_SIZE),
    );

    let l_resp = ui.interact(
        left_arrow_rect,
        ui.id().with("zoombar_left"),
        Sense::click(),
    );
    let r_resp = ui.interact(
        right_arrow_rect,
        ui.id().with("zoombar_right"),
        Sense::click(),
    );
    draw_arrow_button(painter, left_arrow_rect, true, l_resp.hovered(), theme);
    draw_arrow_button(painter, right_arrow_rect, false, r_resp.hovered(), theme);

    let bar_len = (max_val - min_val).max(min_bar);
    let pan_step = (bar_len * 0.2).max(min_bar * 0.5);
    if l_resp.clicked() {
        min_val = (min_val - pan_step).max(0.0);
        max_val = (min_val + bar_len).min(1.0);
        changed = true;
    }
    if r_resp.clicked() {
        max_val = (max_val + pan_step).min(1.0);
        min_val = (max_val - bar_len).max(0.0);
        changed = true;
    }

    // Track between arrows
    let track_left = left_arrow_rect.max.x + SCROLL_BAR_PADDING;
    let track_right = right_arrow_rect.min.x - SCROLL_BAR_PADDING;
    let grip_w = SCROLL_BAR_SIZE;
    let draggable_w = (track_right - track_left - 2.0 * grip_w).max(1.0);

    let thumb_left = track_left + grip_w + min_val * draggable_w;
    let thumb_right = track_left + grip_w + max_val * draggable_w;

    let left_grip_rect = Rect::from_min_max(
        Pos2::new(thumb_left - grip_w, rect.min.y + 2.0),
        Pos2::new(thumb_left, rect.max.y - 2.0),
    );
    let middle_rect = Rect::from_min_max(
        Pos2::new(thumb_left, rect.min.y + 2.0),
        Pos2::new(thumb_right.max(thumb_left + 6.0), rect.max.y - 2.0),
    );
    let right_grip_rect = Rect::from_min_max(
        Pos2::new(middle_rect.max.x, rect.min.y + 2.0),
        Pos2::new(middle_rect.max.x + grip_w, rect.max.y - 2.0),
    );

    let lg_resp = ui
        .interact(left_grip_rect, ui.id().with("zoombar_lgrip"), Sense::drag())
        .on_hover_cursor(CursorIcon::ResizeHorizontal);
    let mid_resp = ui
        .interact(middle_rect, ui.id().with("zoombar_mid"), Sense::drag())
        .on_hover_cursor(CursorIcon::Grab);
    let rg_resp = ui
        .interact(
            right_grip_rect,
            ui.id().with("zoombar_rgrip"),
            Sense::drag(),
        )
        .on_hover_cursor(CursorIcon::ResizeHorizontal);

    if lg_resp.dragged() {
        let dv = lg_resp.drag_delta().x / draggable_w;
        min_val = (min_val + dv).clamp(0.0, (max_val - min_bar).max(0.0));
        changed = true;
    }
    if rg_resp.dragged() {
        let dv = rg_resp.drag_delta().x / draggable_w;
        max_val = (max_val + dv).clamp((min_val + min_bar).min(1.0), 1.0);
        changed = true;
    }
    if mid_resp.dragged() {
        let dv = mid_resp.drag_delta().x / draggable_w;
        let len = max_val - min_val;
        min_val = (min_val + dv).clamp(0.0, (1.0 - len).max(0.0));
        max_val = (min_val + len).min(1.0);
        changed = true;
    }

    // Paint thumb & grips
    let mid_color = if mid_resp.dragged() {
        theme.scrollbar_pressed
    } else if mid_resp.hovered() {
        theme.scrollbar_hover
    } else {
        theme.scrollbar_control
    };
    painter.rect_filled(middle_rect, CornerRadius::ZERO, mid_color);

    for (g_rect, resp) in [(left_grip_rect, &lg_resp), (right_grip_rect, &rg_resp)] {
        let c = if resp.dragged() {
            theme.scrollbar_pressed
        } else if resp.hovered() {
            theme.scrollbar_hover
        } else {
            theme.scrollbar_control
        };
        painter.rect_filled(g_rect, CornerRadius::same(2), c);
        painter.rect_stroke(
            g_rect,
            CornerRadius::same(2),
            Stroke::new(1.0, theme.border),
            egui::StrokeKind::Middle,
        );
        // Grip vertical notch
        let cx = g_rect.center().x;
        painter.line_segment(
            [
                Pos2::new(cx, g_rect.min.y + 3.0),
                Pos2::new(cx, g_rect.max.y - 3.0),
            ],
            Stroke::new(1.0, theme.dimmed_text),
        );
    }

    if changed {
        let new_zoom = (1.0 - (max_val - min_val)).clamp(0.0, 1.0);
        let new_scroll = if new_zoom > 1e-6 {
            (min_val / new_zoom).clamp(0.0, 1.0)
        } else {
            0.0
        };
        state.curve_editor.view.horizontal_zoom = new_zoom;
        state.curve_editor.view.horizontal_scroll = new_scroll;
    }
}

fn draw_arrow_button(
    painter: &egui::Painter,
    rect: Rect,
    left: bool,
    hovered: bool,
    theme: &AceTheme,
) {
    if hovered {
        painter.rect_filled(rect, CornerRadius::ZERO, theme.scrollbar_hover);
    }
    let c = rect.center();
    let pts = if left {
        vec![
            Pos2::new(c.x - 3.0, c.y),
            Pos2::new(c.x + 2.0, c.y - 3.5),
            Pos2::new(c.x + 2.0, c.y + 3.5),
        ]
    } else {
        vec![
            Pos2::new(c.x + 3.0, c.y),
            Pos2::new(c.x - 2.0, c.y - 3.5),
            Pos2::new(c.x - 2.0, c.y + 3.5),
        ]
    };
    painter.add(egui::Shape::convex_polygon(
        pts,
        theme.scrollbar_arrow,
        Stroke::NONE,
    ));
}
