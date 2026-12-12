//! Optional scene transport and tools for the stock clip timeline.
use super::{
    extras::{camera_curve, evaluate_camera_fx, CameraKey},
    host::BeeAnimatePlugin,
    project::{properties, SceneTrack, Values},
    ui::{self, BeeExtrasAction, ProToolTab},
};
use crate::{
    anim_editor::{
        constants::{MAX_ANIMATION_LENGTH, TICK_FREQUENCY},
        state::PlayState,
    },
    plugin_host::native::NativeHostCtx,
};
use egui::{Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2};
use glam::{EulerRot, Mat3};
use rustudio_render::camera::Camera;

use crate::anim_editor::{surfaces as form, theme::AceTheme};
const RATE: f32 = TICK_FREQUENCY as f32;
pub fn section(ui: &mut Ui, icon: &str, label: &str) {
    let accent = AceTheme::from_egui(ui.visuals()).accent;
    ui.horizontal(|ui| {
        form::icon(ui, icon, 18., accent);
        ui.label(RichText::new(label).size(14.).strong());
    });
}
pub fn group(ui: &mut Ui, icon: &str, title: &str, content: impl FnOnce(&mut Ui)) {
    form::card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        section(ui, icon, title);
        ui.add_space(2.);
        content(ui);
    });
}
impl CameraKey {
    pub fn capture(c: &Camera) -> Self {
        Self {
            pos: c.pos,
            yaw: c.yaw,
            pitch: c.pitch,
            fov_deg: c.fov_deg,
        }
    }
    pub fn apply(&self, c: &mut Camera) {
        c.pos = self.pos;
        c.yaw = self.yaw;
        c.pitch = self.pitch;
        c.fov_deg = self.fov_deg
    }
}
impl BeeAnimatePlugin {
    pub fn footer(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>, act: &mut BeeExtrasAction) {
        let mut focus = None;
        let p = &mut self.project;
        let compact = ui.available_width() < 230.;
        ui.spacing_mut().button_padding = Vec2::new(5., 2.);
        ui.spacing_mut().item_spacing.x = 3.;
        ui.horizontal_centered(|ui| {
            let label = if p.overview { "Clip" } else { "Scene" };
            if ui
                .button(RichText::new(label).size(11.5))
                .on_hover_text(if p.overview {
                    "Return to the Animation Clip Editor"
                } else {
                    "View all rigs, camera and scene tracks"
                })
                .clicked()
            {
                p.overview = !p.overview;
                p.playing = false;
                self.inner.state.playback.set_play_state(PlayState::Pause);
            }
            let project_button = ui.menu_button(
                RichText::new(if compact { "More ▾" } else { "Project ▾" }).size(11.5),
                |ui| {
                    ui.set_min_width(185.);
                    if compact {
                        for (i, actor) in p.actors.iter().enumerate() {
                            if ui.button(&actor.editor.state.rig_cache.root_name).clicked() {
                                focus = Some(i);
                                ui.close();
                            }
                        }
                    }
                    for (name, kind) in [
                        ("Motion tools", ProToolTab::RetimePhysics),
                        ("Camera", ProToolTab::PropsCamera),
                        ("Pose library", ProToolTab::PosesExport),
                    ] {
                        if ui.button(name).clicked() {
                            self.extras.pro_tab = kind;
                            self.extras.inspector_open = true;
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button("Open project…").clicked() {
                        Self::dialog(ctx, false);
                        ui.close();
                    }
                    if ui.button("Save project…").clicked() {
                        Self::dialog(ctx, true);
                        ui.close();
                    }
                    let count=super::ops::clip_fragments(&self.inner.state).count();
                    if ui.add_enabled(self.inner.state.animation_data.is_some(),egui::Button::new("Open event script"))
                        .on_hover_text(format!("Edit all {count} fragments and shared helpers in Script Editor."))
                        .clicked() {
                        act.open_module=true;
                        ui.close();
                    }
                    if ui.button("Export scene…").clicked() {
                        ctx.requests.push(
                            crate::plugin_host::native::NativePluginRequest::OpenFileDialog {
                                tag: super::project::EXPORT.into(),
                                title: "Export Clip Editor+ scene data".into(),
                                default_name: Some("Scene.luau".into()),
                                filters: vec![("Luau module".into(), vec!["luau".into()])],
                                save: true,
                            },
                        );
                        ui.close();
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    self.recovery.menu(ui, &mut p.confirm_load);
                    if !p.message.is_empty() {
                        ui.separator();
                        ui.label(&p.message);
                    }
                },
            );
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(color) = self.recovery.indicator() {
                let response = project_button.response;
                ui.painter().circle_filled(response.rect.right_top() + Vec2::new(-1., 1.), 2.5, color);
                response.on_hover_text(self.recovery.status());
            }
            if !compact && !p.actors.is_empty() {
                ui.separator();
                let title = &self.inner.state.rig_cache.root_name;
                let label = if title.chars().count() > 14 {
                    format!("{}…", title.chars().take(12).collect::<String>())
                } else {
                    title.clone()
                };
                ui.menu_button(RichText::new(format!("{label} ▾")).size(11.5), |ui| {
                    ui.label(title);
                    ui.separator();
                    for (i, a) in p.actors.iter().enumerate() {
                        if ui.button(&a.editor.state.rig_cache.root_name).clicked() {
                            focus = Some(i);
                            ui.close();
                        }
                    }
                });
            }
            if !p.message.is_empty() && ui.available_width() > 70. {
                ui.add(egui::Label::new(RichText::new(&p.message).size(11.)).truncate())
                    .on_hover_text(&p.message);
            }
        });
        if let Some(i) = focus {
            self.focus_actor(i, ctx.doc);
            self.project.overview = false;
            self.project.playing = false;
        }
    }
    pub fn scene_ui(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        let theme = AceTheme::from_egui(ui.visuals());
        let end = self.end_tick();
        let mut t = self.inner.state.playback.playhead.clamp(0, end);
        if !ui.ctx().egui_wants_keyboard_input() && ui.input(|i| i.key_pressed(egui::Key::Space)) {
            self.project.playing ^= true;
            if self.project.playing && t == end {
                t = 0
            }
            self.project.clock = t as f64;
        }
        let fps = self.inner.state.frame_rate.max(1);
        let step = super::ops::ticks_per_frame(fps).max(1);
        if self.project.playing {
            let p = &mut self.project;
            p.clock += ui.input(|i| i.stable_dt).min(0.1) as f64 * RATE as f64;
            let wraps = if p.looping {
                (p.clock / end as f64).floor() as u32
            } else {
                0
            };
            if p.clock >= end as f64 {
                if p.looping {
                    p.clock %= end as f64
                } else {
                    p.clock = end as f64;
                    p.playing = false
                }
            }
            let next = p.clock.round() as i32;
            if let Some(preview) = &mut self.inner.state.event_preview {
                preview.advance(t, next, end, false, wraps);
            }
            t = next;
            ui.ctx().request_repaint();
        }
        let old = t;
        let mut focus = None;
        let mut remove = None;
        let mut rows = vec![];
        for e in std::iter::once(&self.inner).chain(self.project.actors.iter().map(|a| &a.editor)) {
            if !e.state.active {
                continue;
            }
            let data = e.state.animation_data.as_ref();
            rows.push((
                format!(
                    "{}   ·   {}",
                    e.state.rig_cache.root_name,
                    data.map_or("New clip", |d| d.metadata.name.as_str())
                ),
                theme.track_text,
                data.map(|d| d.get_summary_ticks()).unwrap_or_default(),
            ));
        }
        let n = rows.len();
        let fx = &self.extras.camera_fx;
        rows.push((
            "Camera".to_owned(),
            theme.track_text,
            fx.keys.keys().copied().collect(),
        ));
        if !fx.shakes.is_empty() || !fx.impacts.is_empty() {
            rows.push((
                "Camera FX".to_owned(),
                theme.track_text,
                fx.shakes
                    .iter()
                    .map(|v| v.tick)
                    .chain(fx.impacts.iter().map(|v| v.tick))
                    .collect(),
            ));
        }
        let first = rows.len();
        for tr in &self.project.tracks {
            let name = ctx
                .doc
                .dom
                .get_by_ref(tr.target)
                .map_or("Missing", |i| i.name.as_str());
            rows.push((
                format!("{}  ·  {}", name, tr.property),
                theme.track_text,
                tr.keys.keys().copied().collect(),
            ));
        }
        egui::ScrollArea::horizontal()
            .id_salt("bee_scene_controls")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    ui.spacing_mut().button_padding = Vec2::new(7., 4.);
                    if ui::ace_icon_btn(ui, "player-skip-back", false, true, 24., "Jump to start")
                        .clicked()
                    {
                        t = 0;
                        self.project.playing = false
                    }
                    if ui::ace_icon_btn(ui, "player-track-prev", false, true, 24., "Previous frame")
                        .clicked()
                    {
                        t = (t - step).max(0)
                    }
                    if ui::ace_icon_btn(
                        ui,
                        if self.project.playing {
                            "player-pause"
                        } else {
                            "player-play"
                        },
                        self.project.playing,
                        true,
                        24.,
                        "Play or pause scene (Space)",
                    )
                    .clicked()
                    {
                        self.project.playing ^= true;
                        if self.project.playing && t >= end {
                            t = 0
                        }
                        self.project.clock = t as f64;
                    }
                    if ui::ace_icon_btn(ui, "player-track-next", false, true, 24., "Next frame")
                        .clicked()
                    {
                        t = (t + step).min(end)
                    }
                    if ui::ace_icon_btn(ui, "repeat", self.project.looping, true, 24., "Loop scene")
                        .clicked()
                    {
                        self.project.looping ^= true;
                    }
                    ui.separator();
                    ui.monospace(format!(
                        "{:.2} / {:.2}s",
                        t as f32 / RATE,
                        end as f32 / RATE
                    ));
                    let mut duration = end as f32 / RATE;
                    if ui
                        .add(
                            egui::DragValue::new(&mut duration)
                                .speed(0.1)
                                .range(0.1..=MAX_ANIMATION_LENGTH as f32 / RATE)
                                .suffix(" s"),
                        )
                        .on_hover_text("Scene duration, at least as long as the last key")
                        .changed()
                    {
                        self.project.duration = (duration * RATE).round() as i32;
                    }
                    ui.separator();
                    self.track_menu(ui, ctx, t);
                    if ui.button("+ Camera key").clicked() {
                        self.extras
                            .camera_fx
                            .keys
                            .insert(t, CameraKey::capture(ctx.cam));
                        self.extras.camera_fx.enabled = true;
                    }
                })
            });
        let label = (ui.available_width() * 0.31).clamp(96., 215.);
        egui::ScrollArea::vertical()
            .id_salt("bee_lanes")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.;
                let width = ui.available_width().max(label + 40.);
                for k in 0..=rows.len() {
                    let (r, _) = ui.allocate_exact_size(
                        Vec2::new(width, if k == 0 { 21. } else { 22. }),
                        Sense::hover(),
                    );
                    let left = r.left() + label;
                    let right = r.right() - 10.;
                    let x = |tick: i32| left + (right - left) * tick as f32 / end as f32;
                    let p = ui.painter_at(r);
                    let lane = Rect::from_min_max(Pos2::new(left - 5., r.top()), r.max);
                    let resp =
                        ui.interact(lane, ui.id().with(("lane", k)), Sense::click_and_drag());
                    let max_labels = ((right - left) / 62.).floor().clamp(2., 16.) as i32;
                    let divisions = (2..=max_labels)
                        .rev()
                        .find(|&n| end % n == 0 && (end / n) % 24 == 0)
                        .unwrap_or(max_labels);
                    p.rect_filled(
                        r,
                        0.,
                        if k % 2 == 0 {
                            theme.track_shaded_bg
                        } else {
                            theme.timeline_bg
                        },
                    );
                    for j in 0..=divisions {
                        let v = end * j / divisions;
                        let xx = x(v);
                        p.vline(
                            xx,
                            r.y_range(),
                            Stroke::new(1., theme.timeline_grid_line_bright),
                        );
                        if k == 0 {
                            p.text(
                                Pos2::new(xx, r.center().y),
                                if j == divisions {
                                    Align2::RIGHT_CENTER
                                } else {
                                    Align2::LEFT_CENTER
                                },
                                format!("{:.2}", v as f32 / RATE),
                                FontId::monospace(10.),
                                theme.timeline_text,
                            );
                        }
                    }
                    if k == 0 {
                        p.text(
                            r.left_center() + Vec2::new(10., 0.),
                            Align2::LEFT_CENTER,
                            "TRACKS",
                            FontId::proportional(11.),
                            theme.timeline_text,
                        );
                    } else {
                        let idx = k - 1;
                        let (title, color, ticks) = &rows[idx];
                        let name_rect = Rect::from_min_max(r.min, Pos2::new(left - 8., r.bottom()));
                        let action =
                            ui.interact(name_rect, ui.id().with(("track", idx)), Sense::click());
                        if action.hovered() || idx == 0 && n > 0 {
                            p.rect_filled(name_rect, 0., theme.track_selected_bg);
                        }
                        let icon = if idx < n {
                            "body-scan"
                        } else if idx == n {
                            "camera"
                        } else if idx < first {
                            "sparkles"
                        } else {
                            "adjustments"
                        };
                        form::paint(
                            ui,
                            Rect::from_center_size(
                                r.left_center() + Vec2::new(15., 0.),
                                Vec2::splat(15.),
                            ),
                            icon,
                            theme.track_text,
                        );
                        p.with_clip_rect(name_rect.intersect(ui.clip_rect())).text(
                            r.left_center() + Vec2::new(30., 0.),
                            Align2::LEFT_CENTER,
                            title,
                            FontId::proportional(12.),
                            *color,
                        );
                        if action.clicked() {
                            if idx < n {
                                focus = Some(idx);
                            } else {
                                self.extras.inspector_open = true;
                                self.project.selected = idx.checked_sub(first);
                                self.extras.pro_tab = if idx < first {
                                    ProToolTab::PropsCamera
                                } else {
                                    ProToolTab::Track
                                };
                            }
                        }
                        if idx < n {
                            action.context_menu(|ui| {
                                if n > 1 && ui.button("Remove rig from scene").clicked() {
                                    remove = Some(idx);
                                    ui.close();
                                }
                            });
                            action.on_hover_text("Open joint tracks in Clip");
                        }
                        for &key in ticks {
                            let center = Pos2::new(x(key), r.center().y);
                            let points =
                                [Vec2::X, Vec2::Y, -Vec2::X, -Vec2::Y].map(|v| center + v * 4.5);
                            p.add(egui::Shape::convex_polygon(
                                points.to_vec(),
                                theme.keyframe_default.fill(key == t),
                                Stroke::new(1., theme.keyframe_default.stroke(key == t)),
                            ));
                        }
                    }
                    // A drag starting on a scene diamond retimes it. Empty space scrubs.
                    if resp.drag_started() && (k == n + 1 || k > first) {
                        if let Some(start) = ui.input(|i| i.pointer.press_origin()) {
                            self.project.key_drag = rows[k - 1]
                                .2
                                .iter()
                                .copied()
                                .find(|&v| (x(v) - start.x).abs() < 7.)
                                .map(|v| (k, v));
                        }
                    }
                    if resp.drag_stopped() {
                        if let Some((row, source)) = self.project.key_drag.take() {
                            if row == k && source != t {
                                let moved = if k == n + 1 {
                                    let fx = &mut self.extras.camera_fx;
                                    if super::project::move_key(&mut fx.keys, source, t) {
                                        if let Some(curve) = fx.easing.remove(&source) {
                                            fx.easing.insert(t, curve);
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                } else if k > first {
                                    super::project::move_key(
                                        &mut self.project.tracks[k - first - 1].keys,
                                        source,
                                        t,
                                    )
                                } else {
                                    false
                                };
                                if moved {
                                    self.step_all(ctx.doc, Some(ctx.cam));
                                } else {
                                    self.project.message = "Key already exists at that time".into();
                                }
                            }
                        }
                    }
                    if let Some(pos) = resp
                        .interact_pointer_pos()
                        .filter(|_| resp.clicked() || resp.dragged())
                    {
                        let before = t;
                        t = (((pos.x - left) / (right - left) * end as f32 / step as f32).round()
                            as i32
                            * step)
                            .clamp(0, end);
                        if k > 0 && self.project.key_drag.is_none() {
                            if let Some(&key) = rows[k - 1]
                                .2
                                .iter()
                                .min_by_key(|&&v| (v - t).abs())
                                .filter(|&&v| (x(v) - pos.x).abs() < 7.)
                            {
                                t = key
                            }
                        }
                        if let Some(preview) = &mut self.inner.state.event_preview {
                            preview.scrub(before, t);
                        }
                        self.project.playing = false;
                    }
                    p.vline(x(t), r.y_range(), Stroke::new(1.6, theme.scrubber));
                }
            });
        self.inner.state.playback.playhead = t;
        if t != old {
            self.project.clock = t as f64;
        }
        if let Some(i) = focus {
            if i > 0 {
                self.focus_actor(i - 1, ctx.doc)
            }
            self.project.overview = false;
            self.project.playing = false;
        }
        if let Some(i) = remove {
            if i == 0 {
                self.focus_actor(0, ctx.doc)
            }
            let mut actor = self.project.actors.remove(i.saturating_sub(1));
            super::extras::reset_animated_props(ctx.doc, &actor.props);
            actor.editor.release(ctx.doc);
        }
    }
    pub fn inspector(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) -> BeeExtrasAction {
        let mut act = BeeExtrasAction::default();
        form::style(ui);
        ui.spacing_mut().button_padding = Vec2::new(7., 5.);
        ui.spacing_mut().slider_width = 121.;
        let t = AceTheme::from_egui(ui.visuals());
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 3. * ui.spacing().item_spacing.x) / 4.;
            for (kind, name, icon) in [
                (ProToolTab::RetimePhysics, "Motion", "wave-sine"),
                (ProToolTab::PropsCamera, "Camera", "camera"),
                (ProToolTab::PosesExport, "Poses", "body-scan"),
                (ProToolTab::Track, "Track", "timeline"),
            ] {
                let selected = self.extras.pro_tab == kind;
                let (r, resp) = ui.allocate_exact_size(Vec2::new(width, 50.), Sense::click());
                if selected || resp.hovered() {
                    ui.painter().rect_filled(
                        r,
                        6,
                        if selected {
                            t.accent.gamma_multiply(0.15)
                        } else {
                            t.border
                        },
                    );
                }
                let color = if selected { t.accent } else { t.text };
                form::paint(
                    ui,
                    Rect::from_center_size(r.center() - Vec2::new(0., 9.), Vec2::splat(19.)),
                    icon,
                    color,
                );
                ui.painter().text(
                    r.center() + Vec2::new(0., 11.),
                    Align2::CENTER_CENTER,
                    name,
                    FontId::proportional(12.),
                    color,
                );
                if resp.clicked() {
                    self.extras.pro_tab = kind;
                }
            }
        });
        ui.add_space(2.);
        egui::ScrollArea::vertical()
            .id_salt(("bee_properties", self.extras.pro_tab as u8))
            .auto_shrink([false, false])
            .show(ui, |ui| match self.extras.pro_tab {
                ProToolTab::RetimePhysics => ui::show_retime_physics_tab(
                    ui,
                    &mut self.inner.state,
                    &mut self.extras,
                    &mut act,
                ),
                ProToolTab::PosesExport => {
                    ui::show_poses_export_tab(ui, &mut self.inner.state, &mut self.extras, &mut act)
                }
                ProToolTab::PropsCamera => {
                    let t = self.inner.state.playback.playhead;
                    group(ui, "camera", "Camera keys", |ui| {
                        camera_editor(ui, &mut self.extras.camera_fx, t, ctx.cam, &mut act)
                    });
                    ui::show_props_camera_tab(
                        ui,
                        &mut self.inner.state,
                        &mut self.extras,
                        ctx.doc,
                        ctx.cam,
                        &mut act,
                    );
                }
                ProToolTab::Track => {
                    self.track_list(ui, ctx);
                    if self.project.selected.is_some() {
                        group(ui, "keyframe", "Keyframe", |ui| {
                            self.track_controls(ui, ctx, &mut act)
                        });
                    }
                }
            });
        act
    }
    fn track_menu(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>, t: i32) {
        ui.menu_button("+ Track", |ui| {
            ui.weak("Selected object and lighting");
            let r = ctx.doc.selection.first().copied();
            let mut targets = vec![];
            if let Some(r) = r {
                targets.push(r)
            }
            if let Some(l) = ctx.doc.find_child(ctx.doc.dom.root_ref(), "Lighting") {
                if !targets.contains(&l) {
                    targets.push(l)
                }
            }
            for r in targets {
                let Some(i) = ctx.doc.dom.get_by_ref(r) else {
                    continue;
                };
                for &name in properties(i.class.as_str()) {
                    if ui.button(format!("{}  ·  {}", i.name, name)).clicked() {
                        let index = self
                            .project
                            .tracks
                            .iter()
                            .position(|v| v.target == r && v.property == name)
                            .unwrap_or_else(|| {
                                let mut tr = SceneTrack {
                                    target: r,
                                    property: name.into(),
                                    keys: Default::default(),
                                };
                                tr.capture(ctx.doc, t);
                                self.project.tracks.push(tr);
                                self.project.tracks.len() - 1
                            });
                        self.project.selected = Some(index);
                        self.extras.inspector_open = true;
                        self.extras.pro_tab = ProToolTab::Track;
                        ui.close();
                    }
                }
            }
        });
    }
    fn track_list(&mut self, ui: &mut Ui, ctx: &mut NativeHostCtx<'_>) {
        group(ui, "timeline", "Property tracks", |ui| {
            if self.project.tracks.is_empty() {
                ui.weak(
                    "Select a part, light or emitter in Explorer, then pick a property to animate.",
                );
            }
            for (i, tr) in self.project.tracks.iter().enumerate() {
                let name = ctx
                    .doc
                    .dom
                    .get_by_ref(tr.target)
                    .map_or("Missing", |i| i.name.as_str());
                if ui
                    .add(
                        egui::Button::selectable(
                            self.project.selected == Some(i),
                            format!("{name}   /   {}", tr.property),
                        )
                        .truncate(),
                    )
                    .clicked()
                {
                    self.project.selected = Some(i);
                }
            }
            ui.horizontal_wrapped(|ui| {
                self.track_menu(ui, ctx, self.inner.state.playback.playhead);
                if !self.project.overview && ui.button("Open scene timeline").clicked() {
                    self.project.overview = true;
                    self.inner.state.playback.set_play_state(PlayState::Pause);
                }
            });
        });
    }
    fn track_controls(
        &mut self,
        ui: &mut Ui,
        ctx: &mut NativeHostCtx<'_>,
        act: &mut BeeExtrasAction,
    ) {
        let Some(i) = self.project.selected else {
            return;
        };
        let Some(tr) = self.project.tracks.get_mut(i) else {
            return;
        };
        let t = self.inner.state.playback.playhead;
        ui.label(RichText::new(&tr.property).strong());
        ui.horizontal(|ui| {
            if ui.button("+ Key here").clicked() {
                let v = tr.sample(t);
                if let Some(v) = v {
                    tr.keys.insert(t, v);
                } else {
                    tr.capture(ctx.doc, t)
                }
            }
            if ui
                .add_enabled(tr.keys.contains_key(&t), egui::Button::new("Delete key"))
                .clicked()
            {
                tr.keys.remove(&t);
                act.needs_rig_step = true
            }
        });
        if let Some(value) = tr.keys.get_mut(&t) {
            match value {
                Values::Scalar(v) => {
                    act.needs_rig_step |= ui
                        .add(egui::DragValue::new(v).speed(0.1).prefix("Value  "))
                        .changed();
                }
                Values::Transform(x) => {
                    act.needs_rig_step |= xyz(ui, "Position", &mut x.pos);
                    let (a, b, c) = x.rot.to_euler(EulerRot::XYZ);
                    let mut rot = glam::vec3(a, b, c) * 180. / std::f32::consts::PI;
                    if xyz(ui, "Rotation (degrees)", &mut rot) {
                        x.rot = Mat3::from_euler(
                            EulerRot::XYZ,
                            rot.x.to_radians(),
                            rot.y.to_radians(),
                            rot.z.to_radians(),
                        );
                        act.needs_rig_step = true
                    }
                }
            }
        } else {
            ui.weak("Scrub to a diamond or add a key to edit values.");
        }
        if ui.button("Remove track").clicked() {
            self.project.tracks.remove(i).clear(ctx.doc);
            self.project.selected = None;
        }
    }
}
fn xyz(ui: &mut Ui, label: &str, v: &mut glam::Vec3) -> bool {
    ui.label(label);
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        for (i, name) in ["X  ", "Y  ", "Z  "].iter().enumerate() {
            changed |= ui
                .add(egui::DragValue::new(&mut v[i]).speed(0.1).prefix(*name))
                .changed();
        }
    });
    changed
}
fn camera_editor(
    ui: &mut Ui,
    fx: &mut super::extras::CameraFxState,
    t: i32,
    cam: &Camera,
    act: &mut BeeExtrasAction,
) {
    let theme = AceTheme::from_egui(ui.visuals());

    ui.horizontal_wrapped(|ui| {
        act.needs_rig_step |= form::toggle(ui, &mut fx.enabled, "Enabled").changed();
        if form::toggle(ui, &mut fx.pip_preview, "Monitor").changed() && fx.pip_preview {
            fx.enabled = true;
        }
        if form::toggle(ui, &mut fx.lock_viewport, "Lock view").changed() {
            act.needs_rig_step = true;
            if fx.lock_viewport {
                fx.enabled = true;
            }
        }
    });
    ui.horizontal(|ui| {
        if form::primary(ui, "+  Key view").clicked() {
            fx.enabled = true;
            fx.keys.insert(t, CameraKey::capture(cam));
            act.needs_rig_step = true;
        }
        if ui
            .add_enabled(fx.keys.contains_key(&t), egui::Button::new("Remove"))
            .clicked()
        {
            fx.keys.remove(&t);
            fx.easing.remove(&t);
            act.needs_rig_step = true;
        }
        ui.weak(format!(
            "{} {}",
            fx.keys.len(),
            if fx.keys.len() == 1 { "key" } else { "keys" }
        ));
    });
    if let Some(key) = fx.keys.get_mut(&t) {
        act.needs_rig_step |= xyz(ui, "Position", &mut key.pos);
        ui.horizontal_wrapped(|ui| {
            for (v, label) in [(&mut key.yaw, "Yaw "), (&mut key.pitch, "Pitch ")] {
                let mut deg = v.to_degrees();
                if ui
                    .add(
                        egui::DragValue::new(&mut deg)
                            .prefix(label)
                            .suffix("°")
                            .speed(0.2),
                    )
                    .changed()
                {
                    *v = deg.to_radians();
                    act.needs_rig_step = true
                }
            }
        });
        act.needs_rig_step |= ui
            .add(egui::Slider::new(&mut key.fov_deg, 15.0..=120.0).text("FOV"))
            .changed();
    } else if let Some(c) = evaluate_camera_fx(fx, t, 30) {
        ui.weak(format!("Interpolated view   ·   {:.1}°", c.fov_deg));
    }
    if let Some((&start, _)) = fx
        .keys
        .range(..=t)
        .next_back()
        .filter(|(s, _)| fx.keys.keys().next_back() != Some(*s))
    {
        section(ui, "ease-in-out", "Transition to next key");
        let handles = fx.easing.entry(start).or_insert([0., 1.]);
        ui.horizontal(|ui| {
            for (s, p) in [
                ("Linear", [1. / 3., 2. / 3.]),
                ("Smooth", [0., 1.]),
                ("Ease in", [0., 0.]),
                ("Ease out", [1., 1.]),
            ] {
                if ui.button(s).clicked() {
                    *handles = p;
                    act.needs_rig_step = true
                }
            }
        });
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 92.), Sense::hover());
        ui.painter()
            .rect_filled(r, 4., Color32::from_black_alpha(60));
        let r = r.shrink(8.);
        let pos = |x: f32, y: f32| Pos2::new(r.left() + x * r.width(), r.bottom() - y * r.height());
        for i in 0..2 {
            let pt = pos((i + 1) as f32 / 3., handles[i]);
            let q = ui.interact(
                Rect::from_center_size(pt, Vec2::splat(18.)),
                ui.id().with(("control", i)),
                Sense::drag(),
            );
            if let Some(m) = q.interact_pointer_pos().filter(|_| q.dragged()) {
                handles[i] = ((r.bottom() - m.y) / r.height()).clamp(0., 1.);
                act.needs_rig_step = true;
            }
            ui.painter().line_segment(
                [pos(i as f32, i as f32), pt],
                Stroke::new(1., theme.timeline_text),
            );
            ui.painter().circle_filled(pt, 4., theme.tangent_control);
        }
        ui.painter().add(egui::Shape::line(
            (0..=48)
                .map(|i| {
                    let a = i as f32 / 48.;
                    pos(a, camera_curve(a, *handles))
                })
                .collect(),
            Stroke::new(2., theme.accent),
        ));
    }
}
