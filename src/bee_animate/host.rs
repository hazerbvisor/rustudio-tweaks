//! Modular [`NativePlugin`] host adapter for **Clip Editor Plus** built directly on top
//! of Rustudio's stock [`AnimationEditorPlugin`].
//!
//! All core Studio UI, 3D gizmos, local/world transforms, snapping, IK, FACS,
//! AnimSaves, Publish, FBX/RBXM, and auto-recovery come directly from
//! `AnimationEditorPlugin`, enhanced with Clip Editor Plus's Eclipse & mobile extensions!

use std::any::Any;
use std::path::PathBuf;

use egui::{Ui, UiBuilder, Vec2};
use rustudio_core::doc::Document;
use rustudio_render::render::LineVertex;

use crate::anim_editor::host::AnimationEditorPlugin;
use crate::anim_editor::ops as ace_ops;
use crate::anim_editor::state::{ActiveDialog, EditorMode};
use crate::anim_editor::ui_curve_editor::fit_curve_view;
use crate::bee_animate::extras::{
    add_selected_prop, append_onion_and_path_lines, draw_camera_fx_overlays, draw_motion_path_dots,
    evaluate_camera_fx, step_animated_props,
};
use crate::bee_animate::ui::{
    show_extension_bar, show_extension_windows, show_mini_bar, BeeExtrasState, CollapseMode,
};
use crate::plugin_host::native::{
    NativeHostCtx, NativePlugin, NativePluginEntry, NativePluginMeta, NativePluginRequest,
    NativeViewportCtx, NativeWidgetSpec,
};

/// Stable plugin id under [`crate::plugin_host::PluginHost`].
pub const PLUGIN_ID: &str = "rustudio_BeeAnimate";
/// Shell capability / ribbon action id owned by Clip Editor Plus.
pub const CAPABILITY: &str = "bee_animate";

pub const META: NativePluginMeta = NativePluginMeta {
    id: PLUGIN_ID,
    display_name: "Clip Editor+",
    description: "Enhanced Animation Clip Editor with Eclipse & mobile-friendly tools (collapsible mini-timeline, touch bar, easing presets, body-map, onion skin, motion paths, retiming, physics bake & linked event scripts)",
    builtin_tool: None,
    capability: Some(CAPABILITY),
    widget: Some(NativeWidgetSpec {
        id: "BeeAnimate",
        title: "Clip Editor+",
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
    /// Clip Editor Plus-specific extensions (mini-timeline, touch bar, onion skin, motion paths,
    /// body-map, props, camera FX, physics bake, poses).
    pub extras: BeeExtrasState,
    pub project: super::project::Project,
    pub ghost_id: Option<rbx_dom_weak::types::Ref>,
    pub monitor: Option<egui::TextureId>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) recovery: super::recovery::Recovery,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) project_file: Option<PathBuf>,
    pub(super) suspended: Option<(u64, Vec<u8>, i32)>,
}

impl BeeAnimatePlugin {
    pub(crate) fn restore_suspended(&mut self, ctx: &mut NativeHostCtx<'_>) {
        #[cfg(not(target_arch = "wasm32"))]
        if ctx.interactive && !ctx.is_playing {
            self.begin_recovery(ctx.doc);
        }
        if let Some((id, data, t)) = self.suspended.take() {
            if ctx.doc.id == id {
                match self.decode(ctx.doc, &data) {
                    Ok(()) => {
                        self.inner.state.playback.playhead = t;
                        self.step_all(ctx.doc, Some(ctx.cam));
                    }
                    Err(e) => self.project.message = e,
                }
            }
        }
    }

    fn sync_modules(&mut self, ctx: &mut NativeHostCtx<'_>, open: bool) {
        for (index, editor) in std::iter::once(&mut self.inner)
            .chain(self.project.actors.iter_mut().map(|a| &mut a.editor)).enumerate() {
            match super::live::sync(ctx.doc, &mut editor.state, open && index == 0) {
                Ok(Some(r)) => ctx.requests.push(NativePluginRequest::OpenScript(r)),
                Ok(None) => {}
                Err(e) => self.project.message = e,
            }
        }
    }

    pub(crate) fn dispatch_previews(&mut self, ctx: &mut NativeHostCtx<'_>) {
        use crate::anim_editor::state::PlayState;
        let state = &mut self.inner.state;
        let Some(p) = state.event_preview.as_mut() else {
            return;
        };
        if !self.project.playing && state.playback.play_state == PlayState::Pause {
            p.pause();
        }
        let spans = std::mem::take(&mut p.spans);
        let mut effects = std::mem::take(&mut p.test);
        let test = p.test_script.take();
        if ctx.is_playing {
            return;
        }
        let mut scripts = Vec::new();
        if let Some(mut test) = test {
            if let Some((r, source)) = p.link.preview(&test.name,Some(&test.source)) {
                test.module = Some(r);
                test.source = source;
            }
            scripts.push(test);
        }
        for span in spans {
            for editor in
                std::iter::once(&self.inner).chain(self.project.actors.iter().map(|a| &a.editor))
            {
                if let (Some(clip), Some(preview)) =
                    (&editor.state.animation_data, &editor.state.event_preview)
                {
                    span.collect(&clip.events, &preview.settings, &mut effects);
                    let Some(rig) = editor.state.rig_cache.root_ref else {
                        continue;
                    };
                    if !preview.settings.scripts.is_empty() && scripts.len() < 64 {
                        span.visit(&clip.events, &preview.settings, |name, parameter, tick| {
                            if let Some(fragment) =
                                preview.settings.scripts.get(name).filter(|f| f.enabled)
                            {
                                let (module, source) = preview.link.preview(name,None)
                                    .map_or_else(|| (None,fragment.source.clone()), |(r,s)| (Some(r),s));
                                scripts.push(crate::anim_editor::event_preview::Invocation {
                                    module,
                                    rig,
                                    source,
                                    name: name.into(),
                                    parameter: parameter.into(),
                                    tick,
                                    fps: editor.state.frame_rate,
                                    reverse: span.reverse,
                                    scrub: span.scrub,
                                    testing: false,
                                });
                            }
                            scripts.len() < 64
                        });
                    }
                }
            }
        }
        ctx.requests.extend(
            scripts
                .into_iter()
                .map(NativePluginRequest::AnimationFragment),
        );
        let mut sounds = vec![];
        for effect in effects.into_iter().take(64) {
            match ctx.doc.class_of(effect.target).as_deref() {
                Some("Sound") if effect.count == 0 => sounds.push(effect.target),
                Some("ParticleEmitter") if effect.count > 0 => {
                    rustudio_render::effects::emit(
                        ctx.doc.id,
                        effect.target,
                        effect.count.min(1000),
                    );
                }
                _ => {
                    self.project.message =
                        "Missing event preview target. Rebind it in Animation Events.".into()
                }
            }
        }
        if !sounds.is_empty() {
            ctx.requests
                .push(NativePluginRequest::PreviewSounds(sounds));
        }
    }

    fn restore_view(&mut self, c: &mut rustudio_render::camera::Camera) {
        if let Some(before) = self.project.camera_before.take() {
            before.apply(c)
        }
    }
    pub(crate) fn suspend(
        &mut self,
        doc: &mut Document,
        cam: &mut rustudio_render::camera::Camera,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        self.snapshot(doc, true);
        self.restore_view(cam);
        if self.inner.state.active
            || !self.project.tracks.is_empty()
            || !self.extras.camera_fx.keys.is_empty()
            || !self.extras.camera_fx.shakes.is_empty()
            || !self.extras.camera_fx.impacts.is_empty()
        {
            if let Ok(data) = self.encode(doc) {
                self.suspended = Some((doc.id, data, self.inner.state.playback.playhead));
            }
        }
        self.release(doc);
        self.inner.state.last_synced_selection.clear();
    }
    pub fn release(&mut self, doc: &mut Document) {
        self.clear_scene(doc);
        self.inner.release(doc);
    }

    pub fn step_all(
        &mut self,
        doc: &mut Document,
        cam: Option<&mut rustudio_render::camera::Camera>,
    ) {
        self.inner.step_rig(doc);
        let t = self.inner.state.playback.playhead;
        for actor in &mut self.project.actors {
            actor.editor.state.playback.playhead = t;
            actor.editor.step_rig(doc);
            step_animated_props(doc, &actor.editor.state, &actor.props);
        }
        for tr in &self.project.tracks {
            tr.apply(doc, t);
        }
        step_animated_props(doc, &self.inner.state, &self.extras.props);
        if self.extras.camera_fx.enabled
            && self.extras.camera_fx.lock_viewport
            && !self.extras.camera_fx.keys.is_empty()
        {
            if let (Some(c), Some(ec)) = (
                cam,
                evaluate_camera_fx(
                    &self.extras.camera_fx,
                    self.inner.state.playback.playhead,
                    self.inner.state.frame_rate,
                ),
            ) {
                self.project
                    .camera_before
                    .get_or_insert_with(|| super::extras::CameraKey::capture(c));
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
        #[cfg(not(target_arch = "wasm32"))]
        self.snapshot(ctx.doc, true);
        self.restore_view(ctx.cam);
        self.clear_scene(ctx.doc);
        self.inner.on_unload(ctx);
    }

    fn on_place_changed(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.restore_view(ctx.cam);
        self.clear_scene(ctx.doc);
        self.suspended = None;
        #[cfg(not(target_arch = "wasm32"))]
        { self.recovery = Default::default(); }
        self.inner.on_place_changed(ctx);
    }

    fn on_widget_open(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.inner.on_widget_open(ctx);
    }

    fn on_widget_close(&mut self, ctx: &mut NativeHostCtx<'_>) {
        self.suspend(ctx.doc, ctx.cam);
    }

    fn tick(&mut self, ctx: &mut NativeHostCtx<'_>, widget_open: bool) {
        if widget_open && !ctx.is_playing {
            self.restore_suspended(ctx);
            self.sync_actors(ctx);
        }
        self.inner.tick(ctx, widget_open);
        if widget_open && !ctx.is_playing {
            self.sync_modules(ctx, false);
            #[cfg(not(target_arch = "wasm32"))]
            self.snapshot(ctx.doc, false);
            let now = rustudio_core::time::SystemTime::now()
                .duration_since(rustudio_core::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64();
            for a in &mut self.project.actors {
                a.editor.maybe_periodic_autosave(ctx.doc, false, now);
            }
        }
    }

    fn render_widget(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        if ctx.is_playing {
            ui.label("Stop Play to edit the scene.");
            return;
        }
        self.inner.state.viewport_dragger.pivot_mode.get_or_insert_default();
        let editing = matches!(self.inner.state.active_dialog, ActiveDialog::EditEvents(_));
        self.inner
            .state
            .event_preview
            .get_or_insert_with(Default::default)
            .prepare(ctx.doc, editing);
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
                let next_zoom = (self.inner.state.curve_editor.view.horizontal_zoom
                    + (zd - 1.0) * 0.45)
                    .clamp(0.0, 0.98);
                self.inner.state.curve_editor.view.horizontal_zoom = next_zoom;
            }
        }

        // Seamless Curves without one-way "Promote to Curves" modal lock-in!
        if matches!(
            self.inner.state.active_dialog,
            ActiveDialog::PromoteToCurves
        ) {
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
            if crate::anim_editor::playback::step_playback(
                &mut self.inner.state,
                ui.input(|i| i.stable_dt.min(0.1)),
            ) {
                self.step_all(ctx.doc, Some(ctx.cam));
                ui.ctx().request_repaint();
            }
            let act = ui
                .scope_builder(UiBuilder::new().max_rect(panel_rect), |ui| {
                    ui.set_clip_rect(panel_rect);
                    show_mini_bar(ui, &mut self.inner.state, &mut self.extras)
                })
                .inner;
            if act.needs_rig_step {
                self.step_all(ctx.doc, Some(ctx.cam));
            }
            self.dispatch_previews(ctx);
            return;
        }

        let playhead_before = self.inner.state.playback.playhead;
        let mut main_rect = panel_rect;
        let mut dock_act = super::ui::BeeExtrasAction::default();
        if self.extras.inspector_open {
            // Tools are optional and movable. They never resize or replace the clip timeline.
            let mut open = true;
            egui::Window::new("Clip Editor+ Tools")
                .frame(crate::anim_editor::surfaces::window(ui.ctx()))
                .id(egui::Id::new("bee_tools"))
                .collapsible(false)
                .open(&mut open)
                .default_pos(egui::pos2(
                    (panel_rect.right() - 398.).max(8.),
                    (panel_rect.top() - 600.).max(8.),
                ))
                .default_size([356., 534.])
                .min_size([309., 185.])
                .constrain_to(ui.ctx().content_rect().shrink(6.))
                .show(ui.ctx(), |ui| dock_act = self.inspector(ui, ctx));
            self.extras.inspector_open = open;
        }
        if !self.extras.camera_fx.lock_viewport
            || !self.extras.camera_fx.enabled
            || self.extras.camera_fx.keys.is_empty()
        {
            self.restore_view(ctx.cam);
        }
        if self.project.confirm_load.is_some() {
            egui::Window::new("Open project?")
                .frame(crate::anim_editor::surfaces::window(ui.ctx()))
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    crate::anim_editor::surfaces::style(ui);
                    ui.label("Replace the current timeline and unsaved scene tracks?");
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            self.project.confirm_load = None;
                        }
                        if self.project.confirm_load.is_some()
                            && ui.button("Open project").clicked()
                        {
                            let bytes = self.project.confirm_load.take().unwrap();
                            #[cfg(not(target_arch = "wasm32"))]
                            self.snapshot(ctx.doc, true);
                            self.restore_view(ctx.cam);
                            let loaded = self.decode(ctx.doc, &bytes);
                            #[cfg(not(target_arch = "wasm32"))]
                            if loaded.is_ok() {
                                self.recovery.resume();
                                self.snapshot(ctx.doc, true);
                            }
                            match loaded {
                                Ok(()) if self.project.message.is_empty() => {
                                    self.project.message = "Project loaded".into();
                                }
                                Ok(()) => {}
                                Err(e) => self.project.message = e,
                            }
                            self.extras.collapse_mode = CollapseMode::Standard;
                            dock_act.needs_rig_step = true;
                        }
                    });
                });
        }
        let mut bar_act = super::ui::BeeExtrasAction::default();
        if main_rect.width() > 40. && main_rect.height() > 20. {
            let mut bar = main_rect;
            let bar_height = if bar.width() < 600. { 32. } else { 30. };
            bar.min.y = (bar.max.y - bar_height).max(bar.min.y);
            main_rect.max.y = bar.top();
            if self.project.overview {
                ui.scope_builder(UiBuilder::new().max_rect(main_rect.shrink(3.)), |ui| {
                    ui.set_clip_rect(main_rect);
                    self.scene_ui(ui, ctx);
                });
            } else {
                ui.scope_builder(UiBuilder::new().max_rect(main_rect), |ui| {
                    ui.set_clip_rect(main_rect);
                    self.inner.render_widget(ui, ctx);
                });
                if self.inner.state.animation_data.is_some() {
                    bar_act = ui
                        .scope_builder(UiBuilder::new().max_rect(bar), |ui| {
                            ui.set_clip_rect(bar);
                            show_extension_bar(ui, &mut self.inner.state, &mut self.extras)
                        })
                        .inner;
                    bar.max.x =
                        bar.left() + super::ui::footer_width(&self.inner.state, bar.width());
                }
            }
            ui.scope_builder(
                UiBuilder::new().max_rect(bar.shrink2(Vec2::new(4., 0.))),
                |ui| {
                    ui.set_clip_rect(bar);
                    self.footer(ui, ctx, &mut dock_act);
                },
            );
        }
        // If user clicked Curves inside stock Clip Editor, auto-promote without modal wall
        if matches!(
            self.inner.state.active_dialog,
            ActiveDialog::PromoteToCurves
        ) {
            self.inner.state.active_dialog = ActiveDialog::None;
            ace_ops::promote_to_curves(&mut self.inner.state);
            self.inner.state.editor_mode = EditorMode::Curves;
            fit_curve_view(&mut self.inner.state);
            self.step_all(ctx.doc, Some(ctx.cam));
        }

        let win_act = show_extension_windows(
            ui.ctx(),
            &mut self.inner.state,
            &mut self.extras,
            ctx.doc,
            ctx.cam,
        );

        if dock_act.add_selected_prop {
            if let Some(name) = add_selected_prop(ctx.doc, &mut self.extras.props) {
                self.extras.export_status = Some(format!("Added prop '{name}'"));
            }
        }
        if dock_act.open_module || win_act.open_module || self.inner.state.event_preview.as_ref().is_some_and(|p| p.link.committed) {
            self.sync_modules(ctx, dock_act.open_module || win_act.open_module);
        }

        if (self.extras.camera_fx.enabled
            && self.extras.camera_fx.lock_viewport
            && !self.extras.camera_fx.keys.is_empty())
            || dock_act.needs_rig_step
            || bar_act.needs_rig_step
            || win_act.needs_rig_step
            || self.inner.state.playback.playhead != playhead_before
        {
            self.step_all(ctx.doc, Some(ctx.cam));
        }
        self.dispatch_previews(ctx);
    }

    fn owns_viewport(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner.owns_viewport(widget_open, is_playing)
    }

    fn suppress_selection_outline(&self, widget_open: bool, is_playing: bool) -> bool {
        self.inner
            .suppress_selection_outline(widget_open, is_playing)
    }

    fn append_viewport_lines(
        &self,
        doc: &Document,
        widget_open: bool,
        is_playing: bool,
        lines: &mut Vec<LineVertex>,
    ) {
        self.inner
            .append_viewport_lines(doc, widget_open, is_playing, lines);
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
        self.inner.state.viewport_dragger.pivot_mode.get_or_insert_default();
        // Draw Clip Editor Plus's 3D Motion Path spacing dots & Camera PiP / Impact overlays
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
            self.monitor,
        );
        // Delegate 100% of gizmos, picking, rotation, local/world move & snap directly to stock Clip Editor!
        let consumed = self.inner.render_viewport(vctx, widget_open);
        step_animated_props(vctx.doc, &self.inner.state, &self.extras.props);
        consumed
    }

    fn on_file_dialog(&mut self, tag: &str, path: PathBuf, ctx: &mut NativeHostCtx<'_>) {
        match tag {
            super::project::EXPORT => {
                let path = if path.extension().is_none() {
                    path.with_extension("luau")
                } else {
                    path
                };
                self.project.message = self
                    .module_source(ctx.doc)
                    .and_then(|b| super::project::write(&path, b.as_bytes()))
                    .map(|_| "Project exported".into())
                    .unwrap_or_else(|e| e);
            }
            super::project::SAVE => {
                let path = if path.extension().is_none() {
                    path.with_extension("bee")
                } else {
                    path
                };
                self.project.message = self
                    .encode(ctx.doc)
                    .and_then(|b| super::project::write(&path, &b))
                    .map(|_| "Project saved".into())
                    .unwrap_or_else(|e| e);
            }
            super::project::OPEN => match std::fs::read(path) {
                Ok(b) => self.project.confirm_load = Some(b),
                Err(e) => self.project.message = e.to_string(),
            },
            _ => self.inner.on_file_dialog(tag, path, ctx),
        }
    }

    fn on_file_dialog_bytes(
        &mut self,
        tag: &str,
        name: String,
        bytes: Vec<u8>,
        ctx: &mut NativeHostCtx<'_>,
    ) {
        if tag == super::project::OPEN {
            self.project.confirm_load = Some(bytes)
        } else {
            self.inner.on_file_dialog_bytes(tag, name, bytes, ctx);
        }
    }
}
