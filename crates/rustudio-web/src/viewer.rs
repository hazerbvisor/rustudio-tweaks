//! Milestone 1 — Browser 3D Roblox Place Viewer powered by `rustudio-core` + `rustudio-render`.

use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Color32, Key, PointerButton, Pos2, Rect, RichText, Sense, Stroke};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{CFrame, Color3, Color3uint8, Matrix3, Ref, Variant, Vector3};
use rbx_dom_weak::InstanceBuilder;

use rustudio_core::doc::{self, Document};
use rustudio_core::mech;
use rustudio_core::time::Instant;
use rustudio_render::camera::{Camera, CameraPrefs};
use rustudio_render::gpu_caps::GpuCaps;
use rustudio_render::lighting::{self, LightCache};
use rustudio_render::render::{Frame, LineVertex, Renderer};
use rustudio_render::scene::{self, Scene};
use rustudio_render::{clouds, sun_shadow, water};

/// Build the iconic Rustudio demo scene (matching desktop `rustudio --demo`).
pub fn build_demo_place() -> Document {
    let mut doc = Document::new_place();
    doc.title = "Demo Place".to_owned();
    let ws = doc.default_parent();

    let parts: [(&str, u32, [f32; 3], [f32; 3], [u8; 3]); 6] = [
        ("Tower", 1, [-14.0, 6.0, -10.0], [6.0, 12.0, 6.0], [196, 112, 70]),
        ("Ball", 0, [-4.0, 2.0, -4.0], [4.0, 4.0, 4.0], [80, 160, 220]),
        ("Pipe", 2, [8.0, 1.5, -8.0], [10.0, 3.0, 3.0], [110, 190, 120]),
        ("Step", 1, [10.0, 0.5, 4.0], [8.0, 1.0, 8.0], [230, 200, 90]),
        ("Bridge", 1, [-2.0, 8.0, -18.0], [24.0, 1.0, 4.0], [150, 150, 165]),
        ("Lamp", 1, [3.0, 3.0, 6.0], [1.0, 6.0, 1.0], [250, 240, 220]),
    ];
    for (name, shape, p, s, c) in parts {
        doc.insert(ws, doc::new_part(name, shape, Vec3::from(p), Vec3::from(s), c));
    }

    let ramp = doc::new_part(
        "Ramp",
        1,
        Vec3::new(-14.0, 2.0, 0.0),
        Vec3::new(6.0, 4.0, 8.0),
        [196, 112, 70],
    )
    .with_class("WedgePart");
    doc.insert(ws, ramp);

    let model = doc.insert(ws, InstanceBuilder::new("Model").with_name("Statue"));
    doc.insert(
        model,
        InstanceBuilder::new("MeshPart")
            .with_name("StatueMesh")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(4.0, 7.0, 4.0))
            .with_property(
                "CFrame",
                CFrame::new(Vector3::new(18.0, 4.5, -14.0), Matrix3::identity()),
            )
            .with_property("Color", Color3uint8::new(170, 140, 210)),
    );
    doc.insert(
        model,
        doc::new_part(
            "Plinth",
            1,
            Vec3::new(18.0, 0.5, -14.0),
            Vec3::new(6.0, 1.0, 6.0),
            [90, 90, 100],
        ),
    );

    let glass = doc::new_part(
        "Glass",
        1,
        Vec3::new(2.0, 3.0, -12.0),
        Vec3::new(8.0, 6.0, 0.5),
        [180, 220, 255],
    )
    .with_property("Transparency", 0.5f32)
    .with_property("Material", rbx_dom_weak::types::Enum::from_u32(1568)); // Glass
    doc.insert(ws, glass);

    let neon = doc::new_part(
        "NeonStrip",
        1,
        Vec3::new(3.0, 6.25, 6.0),
        Vec3::new(1.2, 0.5, 1.2),
        [255, 220, 140],
    )
    .with_property("Material", rbx_dom_weak::types::Enum::from_u32(288)); // Neon
    let neon_ref = doc.insert(ws, neon);
    doc.insert(
        neon_ref,
        InstanceBuilder::new("PointLight")
            .with_name("PointLight")
            .with_property("Brightness", 2.5f32)
            .with_property("Range", 24.0f32)
            .with_property("Color", Color3::new(1.0, 0.88, 0.62)),
    );

    doc
}

pub struct PlaceViewer {
    pub doc: Document,
    pub scene: Scene,
    pub renderer: Option<Renderer>,
    pub render_state: Option<egui_wgpu::RenderState>,
    pub caps: Option<GpuCaps>,
    pub cam: Camera,
    pub cam_prefs: CameraPrefs,
    pub lights: LightCache,
    pub orbit_mode: bool,
    pub show_grid: bool,
    pub show_shadows: bool,
    pub selected: Option<Ref>,
    pub explorer_filter: String,
    pub status: String,
    pub last_error: Option<String>,
    pub terrain_tris: usize,
    pub drawn_lights: usize,
    fly_held: f32,
    started: Instant,
    terrain_doc_id: Option<u64>,
    file_tx: Sender<(String, Result<Vec<u8>, String>)>,
    file_rx: Receiver<(String, Result<Vec<u8>, String>)>,
}

impl PlaceViewer {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let render_state = cc.wgpu_render_state.clone();
        let (caps, renderer) = if let Some(rs) = &render_state {
            let caps = GpuCaps::of_adapter(&rs.adapter, &rs.device);
            log::info!(
                "Initializing rustudio-render: {} ({:?}, {:?}), max_tex={}, sampled_tex={}, max_varyings={}, reduced={}, compute={}",
                caps.name,
                caps.backend,
                caps.device_type,
                caps.limits.max_texture_dimension_2d,
                caps.limits.max_sampled_textures_per_shader_stage,
                caps.limits.max_inter_stage_shader_variables,
                caps.reduced_bindings(),
                caps.compute()
            );
            let renderer = Renderer::with_caps(&rs.device, &rs.queue, &caps);
            (Some(caps), Some(renderer))
        } else {
            (None, None)
        };

        let (file_tx, file_rx) = mpsc::channel();
        let doc = build_demo_place();
        let mut cam = Camera::default();
        cam.frame(Vec3::new(0.0, 4.0, -6.0), 28.0);

        let mut viewer = Self {
            doc,
            scene: Scene::default(),
            renderer,
            render_state,
            caps,
            cam,
            cam_prefs: CameraPrefs::default(),
            lights: LightCache::default(),
            orbit_mode: false,
            show_grid: false,
            show_shadows: true,
            selected: None,
            explorer_filter: String::new(),
            status: "Loaded Demo Place".to_owned(),
            last_error: None,
            terrain_tris: 0,
            drawn_lights: 0,
            fly_held: 0.0,
            started: Instant::now(),
            terrain_doc_id: None,
            file_tx,
            file_rx,
        };
        viewer.sync_scene();
        viewer.frame_all();
        viewer
    }

    pub fn load_demo(&mut self) {
        self.set_document(build_demo_place(), "Loaded Demo Place");
    }

    pub fn load_baseplate(&mut self) {
        let mut doc = Document::new_place();
        doc.title = "Baseplate".to_owned();
        self.set_document(doc, "Loaded empty Baseplate");
    }

    pub fn open_file_dialog(&self, ctx: egui::Context) {
        let tx = self.file_tx.clone();
        #[cfg(target_arch = "wasm32")]
        rustudio_core::task::spawn_local(async move {
            let handle = rfd::AsyncFileDialog::new()
                .add_filter("Roblox Places & Models", &["rbxl", "rbxlx", "rbxm", "rbxmx"])
                .pick_file()
                .await;
            if let Some(file) = handle {
                let name = file.file_name();
                let bytes = file.read().await;
                let _ = tx.send((name, Ok(bytes)));
                ctx.request_repaint();
            }
        });
        #[cfg(not(target_arch = "wasm32"))]
        let _ = rustudio_core::task::spawn_named("web-open-dialog", move || {
            if let Some(path) = rfd::FileDialog::new()
                .add_filter("Roblox Places & Models", &["rbxl", "rbxlx", "rbxm", "rbxmx"])
                .pick_file()
            {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "place.rbxl".to_owned());
                let res = std::fs::read(&path).map_err(|e| e.to_string());
                let _ = tx.send((name, res));
                ctx.request_repaint();
            }
        });
    }

    pub fn poll_incoming_files(&mut self, ctx: &egui::Context) {
        // 1. Check drag-and-drop files from egui.
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            let name = file
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.path().display().to_string());
            #[cfg(target_arch = "wasm32")]
            {
                let tx = self.file_tx.clone();
                let ctx = ctx.clone();
                rustudio_core::task::spawn_local(async move {
                    let res = file.bytes_async().await;
                    let _ = tx.send((name, res));
                    ctx.request_repaint();
                });
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                let path = file.path().to_path_buf();
                let res = std::fs::read(&path).map_err(|e| e.to_string());
                let _ = self.file_tx.send((name, res));
            }
        }

        // 2. Drain completed file loads.
        while let Ok((name, res)) = self.file_rx.try_recv() {
            match res {
                Ok(bytes) => self.load_bytes(&name, &bytes),
                Err(e) => {
                    self.last_error = Some(format!("Failed to read {name}: {e}"));
                    self.status = format!("Error reading {name}");
                }
            }
        }
    }

    pub fn load_bytes(&mut self, name: &str, bytes: &[u8]) {
        let lower = name.to_ascii_lowercase();
        let is_model = lower.ends_with(".rbxm") || lower.ends_with(".rbxmx");
        let loaded = if is_model {
            Document::decode(bytes).map(|model_dom| {
                let mut doc = Document::new_place();
                doc.title = name.to_owned();
                let ws = doc.default_parent();
                let root_children: Vec<Ref> = model_dom.root().children().to_vec();
                for child in root_children {
                    copy_subtree(&model_dom, child, &mut doc, ws);
                }
                doc
            })
        } else {
            Document::from_place_bytes(bytes, name.to_owned())
        };

        match loaded {
            Ok(doc) => {
                let count = doc.dom.root().children().len();
                let msg = format!(
                    "Loaded {name} ({:.1} KiB, {count} root services)",
                    bytes.len() as f64 / 1024.0
                );
                self.set_document(doc, &msg);
            }
            Err(e) => {
                self.last_error = Some(format!("Could not parse {name}: {e}"));
                self.status = format!("Parse failed: {name}");
            }
        }
    }

    fn set_document(&mut self, doc: Document, status: &str) {
        self.doc = doc;
        self.scene = Scene::default();
        self.lights = LightCache::default();
        self.selected = None;
        self.terrain_doc_id = None;
        self.terrain_tris = 0;
        self.last_error = None;
        if let Some(r) = self.renderer.as_mut() {
            r.clear_items();
            r.clear_terrain();
        }
        self.sync_scene();
        self.frame_all();
        self.status = format!("{status} — {} parts", self.scene.parts.len());
    }

    pub fn sync_scene(&mut self) {
        self.scene.sync(&mut self.doc);
        let changes = self.scene.take_changes();

        if let Some(renderer) = self.renderer.as_mut() {
            if changes.full {
                renderer.clear_items();
                for part in &self.scene.parts {
                    renderer.set_item(part.r, vec![part.draw]);
                }
            } else {
                for r in &changes.removed {
                    renderer.remove_item(*r);
                }
                for r in changes
                    .changed
                    .iter()
                    .chain(changes.moved.iter())
                    .chain(changes.restyled.iter())
                {
                    if let Some(part) = self.scene.get(*r) {
                        renderer.set_item(*r, vec![part.draw]);
                    }
                }
            }
        }

        // Sync voxel terrain whenever the document changes or terrain is marked dirty.
        if self.terrain_doc_id != Some(self.doc.id) || std::mem::take(&mut self.scene.terrain_dirty) {
            self.sync_terrain();
        }
    }

    fn sync_terrain(&mut self) {
        self.terrain_doc_id = Some(self.doc.id);
        let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) else {
            return;
        };
        let device = rs.device.clone();
        renderer.clear_terrain();
        self.terrain_tris = 0;

        let Some(Ok(voxels)) = rustudio_core::terrain::Voxels::from_dom(&self.doc.dom) else {
            return;
        };
        let use2022 = scene::use_2022_materials(&self.doc);
        rustudio_core::terrain::set_use2022(use2022);
        let cube = |m: u8| rustudio_core::terrain_mat::material(m, use2022).is_some_and(|t| t.cube);
        let dirty = rustudio_core::terrain::dirty_chunks(None, &voxels);
        for batch in dirty.chunks(128) {
            let meshed = rustudio_core::terrain::chunk_triangles_many(&voxels, batch, &cube);
            for (key, verts) in batch.iter().zip(meshed) {
                renderer.set_terrain_chunk(&device, *key, &verts);
            }
        }
        self.terrain_tris = renderer.terrain_triangles();
    }

    pub fn frame_all(&mut self) {
        if let Some(sel) = self.selected {
            if let Some(part) = self.scene.get(sel) {
                let radius = (part.size.length() * 0.6).max(4.0);
                self.cam.frame(part.xf.pos, radius);
                return;
            }
        }
        if self.scene.parts.is_empty() {
            self.cam.frame(Vec3::ZERO, 24.0);
            return;
        }
        // Exclude huge baseplates (> 256 studs) when framing so objects stay prominent.
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        let mut used = 0usize;
        for p in &self.scene.parts {
            if p.size.max_element() > 256.0 {
                continue;
            }
            let ext = p.size * 0.5;
            min = min.min(p.xf.pos - ext);
            max = max.max(p.xf.pos + ext);
            used += 1;
        }
        if used == 0 {
            for p in &self.scene.parts {
                let ext = (p.size * 0.5).min(Vec3::splat(64.0));
                min = min.min(p.xf.pos - ext);
                max = max.max(p.xf.pos + ext);
            }
        }
        let center = (min + max) * 0.5;
        let radius = ((max - min).length() * 0.5).clamp(8.0, 250.0);
        self.cam.frame(center, radius);
    }

    pub fn clock_time(&self) -> f32 {
        let Some(l) = self.doc.find_child(self.doc.dom.root_ref(), "Lighting") else {
            return 14.5;
        };
        doc::f32_of(self.doc.prop(l, "ClockTime")).unwrap_or(14.5)
    }

    pub fn set_clock_time(&mut self, hours: f32) {
        if let Some(l) = self.doc.find_child(self.doc.dom.root_ref(), "Lighting") {
            self.doc.set_prop_live(l, rbx_dom_weak::ustr("ClockTime"), Variant::Float32(hours));
        }
    }

    pub fn draw_viewport(&mut self, ui: &mut egui::Ui, dt: f32) {
        self.sync_scene();

        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());

        // Camera controls (Fly & Orbit)
        let wants_kb = ui.ctx().egui_wants_keyboard_input();
        let (shift, alt, scroll_y, pointer_delta) = ui.ctx().input(|i| {
            (
                i.modifiers.shift,
                i.modifiers.alt,
                i.smooth_scroll_delta.y,
                i.pointer.delta(),
            )
        });

        if resp.dragged_by(PointerButton::Secondary) {
            self.cam.rotate(pointer_delta.x, pointer_delta.y, &CameraPrefs::default());
        } else if resp.dragged_by(PointerButton::Middle) {
            self.cam.pan(pointer_delta.x, pointer_delta.y, &self.cam_prefs);
        } else if resp.dragged_by(PointerButton::Primary) && (self.orbit_mode || alt) {
            self.cam.orbit(pointer_delta.x, pointer_delta.y, &CameraPrefs::default());
        }

        if resp.hovered() && scroll_y.abs() > 0.01 {
            let notches = (scroll_y / 120.0).clamp(-8.0, 8.0);
            let dir = resp
                .hover_pos()
                .map(|p| self.cam.ray(rect, p).dir)
                .unwrap_or_else(|| self.cam.forward());
            self.cam.zoom_toward(dir, notches, shift, &self.cam_prefs);
        }

        if !wants_kb {
            let move_dir = ui.ctx().input(|i| {
                let mut v = Vec3::ZERO;
                if i.key_down(Key::W) {
                    v.z += 1.0;
                }
                if i.key_down(Key::S) {
                    v.z -= 1.0;
                }
                if i.key_down(Key::D) {
                    v.x += 1.0;
                }
                if i.key_down(Key::A) {
                    v.x -= 1.0;
                }
                if i.key_down(Key::E) {
                    v.y += 1.0;
                }
                if i.key_down(Key::Q) {
                    v.y -= 1.0;
                }
                v
            });
            if move_dir.length_squared() > 0.0 {
                if shift {
                    self.fly_held = 0.0;
                } else {
                    self.fly_held += dt;
                }
                let ticks = self.fly_held * mech::FLY_TICK_HZ;
                let boost = if ticks <= mech::FLY_RAMP_AFTER_TICKS {
                    1.0
                } else {
                    (ticks / mech::FLY_RAMP_TICKS_PER_STUD).min(mech::FLY_STEP_CAP)
                        / mech::FLY_BASE_STEP
                };
                self.cam.fly(move_dir, dt, shift, boost, &self.cam_prefs);
            } else {
                self.fly_held = 0.0;
            }

            if ui.ctx().input(|i| i.key_pressed(Key::F)) {
                self.frame_all();
            }
        }

        // Click to pick a part in 3D space
        if resp.clicked_by(PointerButton::Primary) && !alt {
            if let Some(p) = resp.interact_pointer_pos() {
                let ray = self.cam.ray(rect, p);
                self.selected = self.pick_part(ray.origin, ray.dir);
            }
        }

        // Build ground grid & selection wireframe lines
        let mut lines = Vec::new();
        if self.show_grid {
            scene::grid_lines(&mut lines, 4.0);
        }
        if let Some(sel) = self.selected {
            if let Some(part) = self.scene.get(sel) {
                push_box_lines(&mut lines, part.xf.pos, part.xf.rot, part.size, [0.15, 0.65, 1.0, 1.0]);
            }
        }

        // Lighting, shadows, sky, water & clouds
        let ppp = ui.ctx().pixels_per_point();
        let size = [
            (rect.width() * ppp).round().max(1.0) as u32,
            (rect.height() * ppp).round().max(1.0) as u32,
        ];
        let planes = rustudio_render::render::frustum(self.cam.view_proj(rect));
        let lights = self.lights.gather(
            &mut self.doc,
            &self.cam,
            &|c, r| rustudio_render::render::sphere_visible(&planes, c, r),
            false,
        );
        self.drawn_lights = lights.len();
        let skybox = self.renderer.as_ref().is_some_and(|r| r.sky_size > 0);
        let zero_irr = [Vec3::ZERO; 6];
        let mut fl = lighting::globals(
            &self.doc,
            &self.cam,
            rect,
            lights.len(),
            skybox,
            &zero_irr,
            &zero_irr,
        );
        let aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let tan_y = (self.cam.fov_deg.to_radians() * 0.5).tan();
        let cascades = sun_shadow::cascades(
            self.cam.pos,
            self.cam.forward(),
            [tan_y * aspect, tan_y],
            fl.sun,
            fl.shadow_softness,
        );
        (fl.globals.sun_casc, fl.globals.sun_sphere, fl.globals.sun_rect) =
            sun_shadow::uniforms(&cascades);
        let shadows = self.show_shadows && fl.shadows;

        let elapsed = self.started.elapsed().as_secs_f32();
        let tex = match (self.renderer.as_mut(), self.render_state.as_ref()) {
            (Some(r), Some(rs)) => r.render(
                rs,
                size,
                &Frame {
                    globals: fl.globals,
                    postfx: fl.postfx,
                    quality: None,
                    cull_view_proj: self.cam.view_proj(rect),
                    fov_y: self.cam.fov_deg.to_radians(),
                    lights: &lights,
                    shadows,
                    immediate_shadows: false,
                    sun_cascades: cascades,
                    lines: &lines,
                    sky: true,
                    water: water::WaterLook {
                        time: elapsed,
                        ..Default::default()
                    },
                    clouds: clouds::look(&self.doc),
                    probe: None,
                    wireframe: false,
                },
            ),
            _ => None,
        };

        let painter = ui.painter_at(rect);
        if let Some(tex_id) = tex {
            painter.image(
                tex_id,
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.rect_filled(rect, 0.0, Color32::from_rgb(24, 26, 32));
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "3D viewport unavailable (no wgpu RenderState)",
                egui::FontId::proportional(15.0),
                Color32::from_rgb(200, 140, 140),
            );
        }

        // Subtle controls hint overlay (bottom-left of viewport)
        let hint_pos = Pos2::new(rect.left() + 10.0, rect.bottom() - 22.0);
        painter.text(
            hint_pos,
            egui::Align2::LEFT_BOTTOM,
            "RMB + WASD/QE: Fly  |  Alt+LMB: Orbit  |  MMB: Pan  |  Scroll: Zoom  |  F: Frame  |  Drop .rbxl/.rbxlx/.rbxm/.rbxmx",
            egui::FontId::proportional(11.5),
            Color32::from_rgba_unmultiplied(235, 240, 248, 195),
        );

        // Hover-drop banner when dragging a file over the browser tab
        let hovering_file = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        if hovering_file {
            painter.rect_filled(
                rect,
                0.0,
                Color32::from_rgba_unmultiplied(15, 35, 65, 160),
            );
            painter.rect_stroke(
                rect.shrink(12.0),
                8.0,
                Stroke::new(2.0, Color32::from_rgb(80, 175, 255)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop .rbxl / .rbxlx / .rbxm / .rbxmx to open in 3D",
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        }
    }

    fn pick_part(&self, origin: Vec3, dir: Vec3) -> Option<Ref> {
        let ray = rustudio_core::math::Ray { origin, dir };
        let mut best: Option<(f32, Ref)> = None;
        for part in &self.scene.parts {
            if part.locked {
                continue;
            }
            if let Some(t) = ray.enter_obb(&part.xf, part.size) {
                if best.is_none_or(|(bt, _)| t < bt) {
                    best = Some((t, part.r));
                }
            }
        }
        best.map(|(_, r)| r)
    }

    pub fn explorer_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Filter:");
            ui.add(
                egui::TextEdit::singleline(&mut self.explorer_filter)
                    .hint_text("Search instances...")
                    .desired_width(f32::INFINITY),
            );
        });
        ui.separator();

        let filter = self.explorer_filter.trim().to_ascii_lowercase();
        let root = self.doc.dom.root_ref();
        let top_children: Vec<Ref> = self
            .doc
            .dom
            .get_by_ref(root)
            .map(|i| i.children().to_vec())
            .unwrap_or_default();

        let mut new_selection = self.selected;
        let mut frame_selection = false;

        egui::ScrollArea::vertical()
            .id_salt("explorer_scroll")
            .max_height(ui.available_height() * 0.58)
            .show(ui, |ui| {
                for child in top_children {
                    draw_explorer_node(
                        ui,
                        &self.doc,
                        child,
                        &filter,
                        0,
                        &mut new_selection,
                        &mut frame_selection,
                    );
                }
            });

        self.selected = new_selection;
        if frame_selection {
            self.frame_all();
        }

        ui.separator();
        ui.label(RichText::new("Selection Inspector").strong());
        if let Some(r) = self.selected {
            if let Some(inst) = self.doc.dom.get_by_ref(r) {
                egui::Grid::new("inspector_grid")
                    .num_columns(2)
                    .spacing([10.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("Name");
                        ui.label(RichText::new(&inst.name).strong());
                        ui.end_row();

                        ui.label("ClassName");
                        ui.label(RichText::new(inst.class.as_str()).monospace());
                        ui.end_row();

                        ui.label("Children");
                        ui.label(format!("{}", inst.children().len()));
                        ui.end_row();

                        if let Some(part) = self.scene.get(r) {
                            ui.label("Position");
                            ui.label(
                                RichText::new(format!(
                                    "{:.2}, {:.2}, {:.2}",
                                    part.xf.pos.x, part.xf.pos.y, part.xf.pos.z
                                ))
                                .monospace(),
                            );
                            ui.end_row();

                            ui.label("Size");
                            ui.label(
                                RichText::new(format!(
                                    "{:.2}, {:.2}, {:.2}",
                                    part.size.x, part.size.y, part.size.z
                                ))
                                .monospace(),
                            );
                            ui.end_row();

                            if let Some(t) = doc::f32_of(self.doc.prop(r, "Transparency")) {
                                ui.label("Transparency");
                                ui.label(format!("{t:.2}"));
                                ui.end_row();
                            }
                        }
                    });
                if ui.button("Frame Selected (F)").clicked() {
                    self.frame_all();
                }
            }
        } else {
            ui.label(
                RichText::new("Click any part in the viewport or Explorer to inspect.")
                    .color(Color32::from_rgb(145, 152, 165)),
            );
        }
    }
}

fn draw_explorer_node(
    ui: &mut egui::Ui,
    doc: &Document,
    r: Ref,
    filter: &str,
    depth: usize,
    selected: &mut Option<Ref>,
    frame_sel: &mut bool,
) {
    if depth > 12 {
        return;
    }
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return;
    };
    let children = inst.children();
    if !filter.is_empty() && !subtree_matches(doc, r, filter, 0) {
        return;
    }

    let label = format!("{} [{}]", inst.name, inst.class.as_str());
    let is_selected = *selected == Some(r);

    if children.is_empty() {
        let resp = ui.selectable_label(is_selected, label);
        if resp.clicked() {
            *selected = Some(r);
        }
        if resp.double_clicked() {
            *selected = Some(r);
            *frame_sel = true;
        }
    } else {
        let default_open = inst.class == "Workspace" || !filter.is_empty();
        let id = ui.make_persistent_id(("exp", r));
        let header = egui::collapsing_header::CollapsingState::load_with_default_open(
            ui.ctx(),
            id,
            default_open,
        );
        header
            .show_header(ui, |ui| {
                let resp = ui.selectable_label(is_selected, label);
                if resp.clicked() {
                    *selected = Some(r);
                }
                if resp.double_clicked() {
                    *selected = Some(r);
                    *frame_sel = true;
                }
            })
            .body(|ui| {
                for &c in children.iter().take(250) {
                    draw_explorer_node(ui, doc, c, filter, depth + 1, selected, frame_sel);
                }
                if children.len() > 250 {
                    ui.label(
                        RichText::new(format!("… {} more children", children.len() - 250))
                            .small()
                            .color(Color32::from_rgb(150, 155, 165)),
                    );
                }
            });
    }
}

fn subtree_matches(doc: &Document, r: Ref, filter: &str, depth: usize) -> bool {
    if depth > 10 {
        return false;
    }
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return false;
    };
    if inst.name.to_ascii_lowercase().contains(filter)
        || inst.class.as_str().to_ascii_lowercase().contains(filter)
    {
        return true;
    }
    inst.children()
        .iter()
        .take(250)
        .any(|&c| subtree_matches(doc, c, filter, depth + 1))
}

fn copy_subtree(src: &rbx_dom_weak::WeakDom, src_ref: Ref, dst: &mut Document, dst_parent: Ref) {
    let Some(inst) = src.get_by_ref(src_ref) else {
        return;
    };
    let mut b = InstanceBuilder::new(inst.class).with_name(inst.name.clone());
    for (k, v) in &inst.properties {
        b = b.with_property(*k, v.clone());
    }
    let new_ref = dst.insert(dst_parent, b);
    for &c in inst.children() {
        copy_subtree(src, c, dst, new_ref);
    }
}

fn push_box_lines(out: &mut Vec<LineVertex>, pos: Vec3, rot: Mat3, size: Vec3, color: [f32; 4]) {
    let h = size * 0.5 + Vec3::splat(0.03);
    let mut c = [Vec3::ZERO; 8];
    for (i, dst) in c.iter_mut().enumerate() {
        let l = Vec3::new(
            if i & 1 == 0 { -h.x } else { h.x },
            if i & 2 == 0 { -h.y } else { h.y },
            if i & 4 == 0 { -h.z } else { h.z },
        );
        *dst = pos + rot * l;
    }
    const EDGES: [(usize, usize); 12] = [
        (0, 1),
        (2, 3),
        (4, 5),
        (6, 7),
        (0, 2),
        (1, 3),
        (4, 6),
        (5, 7),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];
    for (a, b) in EDGES {
        out.push(LineVertex { pos: c[a].to_array(), color });
        out.push(LineVertex { pos: c[b].to_array(), color });
    }
}
