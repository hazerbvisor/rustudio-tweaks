//! Modular [`NativePlugin`] host adapter for **BeeAnimate** built directly on top
//! of Rustudio's stock [`AnimationEditorPlugin`].
//!
//! All core Studio UI, 3D gizmos, local/world transforms, snapping, IK, FACS,
//! AnimSaves, Publish, FBX/RBXM, and auto-recovery come directly from
//! `AnimationEditorPlugin`, enhanced with BeeAnimate's Eclipse & mobile extensions!

use std::any::Any;
use std::path::PathBuf;

use egui::{Ui, UiBuilder, Vec2};
use rustudio_core::doc::Document;
use rustudio_render::render::LineVertex;

use crate::anim_editor::host::AnimationEditorPlugin;
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::state::{ActiveDialog, EditorMode};
use crate::anim_editor::ui_curve_editor::fit_curve_view;
use crate::app::Level;
use crate::bee_animate::extras::{
    add_selected_prop, append_onion_and_path_lines, draw_camera_fx_overlays, draw_motion_path_dots,
    evaluate_camera_fx, reset_animated_props, step_animated_props,
};
use crate::bee_animate::ops::export_modulescript_to_place;
use crate::bee_animate::ui::{
    show_extension_bar, show_extension_windows, show_mini_bar, BeeExtrasState, CollapseMode,
};
use crate::plugin_host::native::{
    NativeHostCtx, NativePlugin, NativePluginEntry, NativePluginMeta, NativePluginRequest,
    NativeViewportCtx, NativeWidgetSpec,
};

/// Stable plugin id under [`crate::plugin_host::PluginHost`].
pub const PLUGIN_ID: &str = "rustudio_BeeAnimate";
/// Shell capability / ribbon action id owned by BeeAnimate.
pub const CAPABILITY: &str = "bee_animate";

pub const META: NativePluginMeta = NativePluginMeta {
    id: PLUGIN_ID,
    display_name: "BeeAnimate",
    description: "Enhanced Animation Clip Editor with Eclipse & mobile-friendly tools (collapsible mini-timeline, touch bar, easing presets, body-map, onion skin, motion paths, retiming, physics bake & ModuleScript export)",
    builtin_tool: None,
    capability: Some(CAPABILITY),
    widget: Some(NativeWidgetSpec {
        id: "BeeAnimate",
        title: "BeeAnimate",
        placement_key: Some("bee_animate"),
        dock_state: "Bottom",
        float_size: [920.0, 340.0],
    }),
    has_bottom_bar: false,
};

pub fn plugin_entry() -> NativePluginEntry {
    NativePluginEntry {
        meta: META,
        factory: Box::new(|| Box::new(BeeAnimatePlugin::default())),
    }
}

#[derive(Default)]
pub struct BeeAnimatePlugin {
    /// Embedded stock Studio Animation Clip Editor — provides 100% of the real UI,
    /// viewport gizmos, transforms, snap, IK, FACS, serialization, and publish!
    pub inner: AnimationEditorPlugin,
    /// BeeAnimate-specific extensions (mini-timeline, touch bar, onion skin, motion paths,
    /// body-map, props, camera FX, physics bake, poses).
    pub extras: BeeExtrasState,
}

impl BeeAnimatePlugin {
    pub fn release(&mut self, doc: &mut Document) {
        reset_animated_props(doc, &self.extras.props);
        self.inner.release(doc);
    }

    pub fn step_all(&mut self, doc: &mut Document, cam: Option<&mut rustudio_render::camera::Camera>) {
        self.inner.step_rig(doc);
        step_animated_props(doc, &self.inner.state, &self.extras.props);
        if self.extras.camera_fx.enabled && self.extras.camera_fx.lock_viewport {
            if let (Some(c), Some(ec)) = (
                cam,
                evaluate_camera_fx(
                    &self.extras.camera_fx,
                    self.inner.state.playback.playhead,
                    self.inner.state.frame_rate,
                ),
            ) {
                c.pos = ec.pos;
                c.yaw = ec.yaw;
                c.pitch = ec.pitch;
                c.fov_deg = ec.fov_deg;
            }
        }
    }
}

impl NativePlugin for BeeAnimatePlugin {
    fn meta(&self) -> NativePluginMeta {
        META
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_load(&mut self) {
        self.inner.on_load();
    }

    fn on_unload(&mut self, ctx: &mut NativeHostCtx<'_>) {
        reset_animated_props(ctx.doc, &self.extras.props);
        self.inner.on_unload(ctx);
    }

    fn on_place_changed(&mut self, ctx: &mut NativeHostCtx<'_>) {
        reset_animated_props(ctx.doc, &self.extras.props);
        self.extras.props.clear();
        self.inner.on_place_changed(ctx);
    }

    fn on_widget_open(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.inner.on_widget_open(ctx);
    }

    fn on_widget_close(&mut self, ctx: &mut NativeHostCtx<'_>) {
        reset_animated_props(ctx.doc, &self.extras.props);
        self.inner.on_widget_close(ctx);
    }

    fn tick(&mut self, ctx: &mut NativeHostCtx<'_>, widget_open: bool) {
        self.inner.tick(ctx, widget_open);
    }

    fn render_widget(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        // Multi-touch Pinch-to-Zoom on the timeline / curve canvas!
        let avail_rect = ui.available_rect_before_wrap();
        let clipped_rect = avail_rect.intersect(ui.clip_rect());
        let panel_rect = if clipped_rect.width() > 20.0 && clipped_rect.height() > 20.0 {
            clipped_rect
        } else {
            avail_rect
        };
        ui.allocate_rect(panel_rect, egui::Sense::hover());
        if ui
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|p| panel_rect.contains(p))
        {
            let zd = ui.ctx().input(|i| i.zoom_delta());
            if (zd - 1.0).abs() > 0.005 {
                let next_zoom =
                    (self.inner.state.curve_editor.view.horizontal_zoom + (zd - 1.0) * 0.45)
                        .clamp(0.0, 0.98);
                self.inner.state.curve_editor.view.horizontal_zoom = next_zoom;
            }
        }

        // Seamless Curves without one-way "Promote to Curves" modal lock-in!
        if matches!(self.inner.state.active_dialog, ActiveDialog::PromoteToCurves) {
            self.inner.state.active_dialog = ActiveDialog::None;
            ace_ops::promote_to_curves(&mut self.inner.state);
            self.inner.state.editor_mode = EditorMode::Curves;
            fit_curve_view(&mut self.inner.state);
            self.step_all(ctx.doc, Some(ctx.cam));
        }

        // Collapsible Mini-Timeline Mode: leaves rig legs & gizmos 100% open!
        if self.extras.collapse_mode == CollapseMode::MiniBar
            && self.inner.state.animation_data.is_some()
        {
            // Keep playback advancing even while collapsed to Mini-Bar!
            if matches!(
                self.inner.state.playback.play_state,
                crate::anim_editor::state::PlayState::Play
                    | crate::anim_editor::state::PlayState::Reverse
            ) {
                let dt = ui.ctx().input(|i| i.stable_dt).min(0.1);
                if let Some(anim) = &self.inner.state.animation_data {
                    let end_tick = anim.metadata.end_tick;
                    if end_tick > 0 {
                        let dir = if self.inner.state.playback.play_state
                            == crate::anim_editor::state::PlayState::Reverse
                        {
                            -1.0
                        } else {
                            1.0
                        };
                        let delta = dt
                            * self.inner.state.playback.playback_speed
                            * (crate::anim_editor::constants::TICK_FREQUENCY as f32)
                            * dir;
                        let next = self.inner.state.playback.playhead as f32 + delta;
                        if anim.metadata.looping {
                            self.inner.state.playback.playhead =
                                next.rem_euclid(end_tick as f32).round() as i32;
                        } else {
                            self.inner.state.playback.playhead =
                                (next.round() as i32).clamp(0, end_tick);
                        }
                        self.step_all(ctx.doc, Some(ctx.cam));
                        ui.ctx().request_repaint();
                    }
                }
            }
            let act = show_mini_bar(ui, &mut self.inner.state, &mut self.extras);
            if act.needs_rig_step {
                self.step_all(ctx.doc, Some(ctx.cam));
            }
            return;
        }

        // Standard Mode: Stock Clip Editor on top + 30px native Touch/Extension Bar under the graph!
        let ext_h = if panel_rect.width() < 600.0 { 32.0 } else { 30.0 };
        let main_h = (panel_rect.height() - ext_h).max(60.0);
        let main_rect = egui::Rect::from_min_size(panel_rect.min, Vec2::new(panel_rect.width(), main_h));
        let bar_rect = egui::Rect::from_min_max(
            egui::Pos2::new(panel_rect.min.x, main_rect.max.y),
            panel_rect.max,
        );

        let playhead_before = self.inner.state.playback.playhead;

        ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
            ui.set_clip_rect(main_rect);
            self.inner.render_widget(ui, ctx);
        });

        // If user clicked Curves inside stock Clip Editor, auto-promote without modal wall
        if matches!(self.inner.state.active_dialog, ActiveDialog::PromoteToCurves) {
            self.inner.state.active_dialog = ActiveDialog::None;
            ace_ops::promote_to_curves(&mut self.inner.state);
            self.inner.state.editor_mode = EditorMode::Curves;
            fit_curve_view(&mut self.inner.state);
            self.step_all(ctx.doc, Some(ctx.cam));
        }

        let bar_act = ui
            .scope_builder(UiBuilder::new().max_rect(bar_rect), |ui| {
                ui.set_clip_rect(bar_rect);
                show_extension_bar(ui, &mut self.inner.state, &mut self.extras)
            })
            .inner;

        let win_act = show_extension_windows(
            ui.ctx(),
            &mut self.inner.state,
            &mut self.extras,
            ctx.doc,
            ctx.cam,
        );

        if win_act.add_selected_prop {
            if let Some(name) = add_selected_prop(ctx.doc, &mut self.extras.props) {
                self.extras.export_status = Some(format!("Added prop '{name}'"));
            }
        }
        if win_act.export_modulescript {
            match export_modulescript_to_place(ctx.doc, &self.inner.state) {
                Ok((r, name)) => {
                    let msg = format!("Exported ModuleScript '{name}' to ReplicatedStorage");
                    self.extras.export_status = Some(msg.clone());
                    ctx.requests.push(NativePluginRequest::Select(vec![r]));
                    ctx.requests.push(NativePluginRequest::Log(Level::Info, msg));
                }
                Err(e) => {
                    self.extras.export_status = Some(format!("Export failed: {e}"));
                }
            }
        }

        if bar_act.needs_rig_step
            || win_act.needs_rig_step
            || self.inner.state.playback.playhead != playhead_before
        {
            self.step_all(ctx.doc, Some(ctx.cam));
        }
    }

    fn owns_viewport(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner.owns_viewport(widget_open, is_playing)
    }

    fn suppress_selection_outline(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner.suppress_selection_outline(widget_open, is_playing)
    }

    fn append_viewport_lines(
        &self,
        doc: &Document,
        widget_open: bool,
        is_playing: bool,
        lines: &mut Vec<LineVertex>,
    ) {
        self.inner.append_viewport_lines(doc, widget_open, is_playing, lines);
        if self.owns_viewport(widget_open, is_playing) {
            append_onion_and_path_lines(
                &self.inner.state,
                &self.extras.onion_skin,
                &self.extras.motion_paths,
                doc,
                lines,
            );
        }
    }

    fn render_viewport(&mut self, vctx: &mut NativeViewportCtx<'_>, widget_open: bool) -> bool {
        if !self.owns_viewport(widget_open, vctx.is_playing) {
            return self.inner.render_viewport(vctx, widget_open);
        }
        // Draw BeeAnimate's 3D Motion Path spacing dots & Camera PiP / Impact overlays
        draw_motion_path_dots(
            vctx.painter,
            vctx.rect,
            vctx.cam,
            vctx.doc,
            &self.inner.state,
            &self.extras.motion_paths,
        );
        draw_camera_fx_overlays(
            vctx.painter,
            vctx.rect,
            vctx.doc,
            &self.inner.state,
            &self.extras.camera_fx,
        );
        // Delegate 100% of gizmos, picking, rotation, local/world move & snap directly to stock Clip Editor!
        let consumed = self.inner.render_viewport(vctx, widget_open);
        step_animated_props(vctx.doc, &self.inner.state, &self.extras.props);
        consumed
    }

    fn on_file_dialog(&mut self, tag: &str, path: PathBuf, ctx: &mut NativeHostCtx<'_>) {
        self.inner.on_file_dialog(tag, path, ctx);
    }

    fn on_file_dialog_bytes(
        &mut self,
        tag: &str,
        name: String,
        bytes: Vec<u8>,
        ctx: &mut NativeHostCtx<'_>,
    ) {
        self.inner.on_file_dialog_bytes(tag, name, bytes, ctx);
    }
}
