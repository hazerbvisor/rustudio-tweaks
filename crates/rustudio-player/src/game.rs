//! State and input shared by Studio and the standalone player.

use std::collections::HashMap;
use egui::Key;
use glam::Vec3;
use rbx_dom_weak::{InstanceBuilder, types::{Ref, Variant}};
use rustudio_core::{doc::{self, Document}, log::{Level, LogLine, tee_log}, mech};
use rustudio_render::{camera::Camera, render::Renderer, scene::Scene};

/// A device without a keyboard or mouse that was given one (Device Simulator).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum InputFlip {
    #[default]
    None,
    /// A console's mouse was clicked: keyboard and mouse on, Gamepad still preferred.
    Mouse,
    /// A key was pressed: keyboard and mouse on, KeyboardAndMouse preferred.
    Key,
}

/// State shared by Studio and the player.
pub struct Game {
    pub phys: crate::keys::PhysicalKeys,
    pub fullscreen: bool,
    pub keep_game_settings: bool,
    pub log_cleared: bool,
    pub log_drained: usize,
    pub viewport_drawn: bool,
    pub doc: Document,
    pub cam: Camera,
    pub scene: Scene,
    /// Cloud asset downloads + disk cache.
    pub assets: rustudio_core::assets::AssetStore,
    pub log: Vec<LogLine>,
    pub account: crate::account::Account,
    /// The running Play / Run session, if any.
    pub play: Option<crate::play::PlaySession>,
    /// Edit-mode on-demand Sound loading and preview playback.
    pub edit_audio: crate::edit_audio::EditAudio,
    pub(crate) play_thread: Option<crate::play_worker::ThreadedPlay>,
    /// Non-blocking Play bootstrap in progress on a background worker thread.
    pub(crate) play_starting: Option<crate::play_worker::PendingPlayStart>,
    /// True on the worker-owned `Game` inside `PlayWorker` (so `start_play`
    /// skips spilling its unused `saved_doc` copy to disk).
    pub(crate) is_play_worker_game: bool,
    /// A play-testing teleport's destination, loading (play_teleport.rs).
    pub(crate) teleport_job: Option<crate::play_teleport::TeleportJob>,
    /// The place the next `start_play` plays instead of the edit document,
    /// and how its player arrives (a teleport).
    pub teleport_to: Option<crate::play_teleport::Teleport>,
    /// The live Team Create (universe, place) the Play session began on.
    pub(crate) play_origin: Option<(u64, u64)>,
    /// Stop without the "■ Stopped" line (a teleport's session change).
    pub(crate) quiet_stop: bool,
    pub(crate) play_input_pose_due: bool,
    /// Fixed frame time for deterministic self-tests.
    pub fixed_dt: Option<f32>,
    /// The rig picker: Some(R15 / R6) is an explicit choice that wins over
    /// the place's setting and the avatar; None (Auto) lets them decide.
    pub play_rig: Option<rustudio_engine::rig::RigType>,
    /// Play opens on the client's view, as Studio does (the self-test's
    /// older steps turn this off to watch the server).
    pub play_shows_client: bool,
    /// Allows multi-client Play (`Server & Clients`) to open separate per-client
    /// tabs/OS windows while keeping the main viewport on Server. Disabled in
    /// single-viewport hosts (`rustudio-player` and `--no-ui`).
    pub allow_multi_window: bool,
    pub game_cursor_hidden: bool,
    /// Cursor commands sent, newest last (the self-test checks them).
    pub cursor_log: Vec<String>,
    /// Test Here: the character's first spawn point (the camera's position).
    pub play_here: Option<Vec3>,
    /// Where the 3D image is: the whole panel, or a simulated device's screen.
    pub viewport_rect: egui::Rect,
    /// Real device safe-area insets `[left, top, right, bottom]` in logical
    /// points (e.g. iOS Dynamic Island / notch & home bar on mobile web/Android).
    /// Used when `device` (the desktop Device Simulator) is `None`.
    pub native_safe_insets: [f32; 4],
    /// The simulated device (Device Simulator) and its place in the panel.
    pub device: Option<crate::device_view::DeviceView>,
    /// The 3D panel, around the device.
    pub view_panel: egui::Rect,
    /// Mouse-as-touch on a simulated phone or tablet, and whether each
    /// finger began over a GUI that took it (gameProcessedEvent).
    pub touch: crate::touch::TouchEmu,
    pub(crate) touch_gpe: HashMap<u32, bool>,
    /// Native multi-touch tracker for real touchscreens (mobile web / Android).
    pub multi_touch: crate::touch::MultiTouchTracker,
    pub(crate) multi_touch_active_frame: bool,
    pub(crate) multi_touch_frame_events: Vec<(crate::touch::TouchEvent, bool)>,
    /// Native hotbar slot captured by an active touch finger (`touch_id -> (start_slot, cur_pos)`).
    pub(crate) hotbar_touch_slot: std::collections::HashMap<u32, (usize, egui::Pos2)>,
    /// Native hotbar slots tapped via direct touch this frame (drained in `game_viewport`).
    pub(crate) pending_hotbar_touch_slots: Vec<usize>,
    /// Native hotbar slot drag-to-reorder moves `(from, to)` queued via touch this frame.
    pub(crate) pending_hotbar_slot_moves: Vec<(usize, usize)>,
    /// Active mouse drag source slot index on the native hotbar.
    pub(crate) hotbar_mouse_drag: Option<usize>,
    /// A key (or a console's mouse) was used on a device without them.
    pub input_flip: InputFlip,
    /// The modifier keys last frame (LeftAlt, Shift and Ctrl count as keys
    /// for the flip above).
    pub(crate) mods_prev: egui::Modifiers,
    /// The Device Simulator's virtual controller is on (its Controller
    /// Emulator panel is open): keys drive a gamepad.
    pub controller_on: bool,
    pub frame_no: u64,
    /// Last `frame_no` on which `sync_view_draws` uploaded scene draws to the GPU.
    pub(crate) last_view_draws_frame: u64,
    pub snap_move: bool,
    pub move_inc: f32,
    pub snap_rotate: bool,
    pub rotate_inc: f32,
    pub local_space: bool,
    /// ScreenGuis / SurfaceGuis / BillboardGuis: textures, fonts, hover, focus.
    pub gui: rustudio_engine::gui::Gui,
    /// The game holds the cursor (UserInputService.MouseBehavior while playing).
    pub game_grab: Option<crate::game_view::LookGrab>,
    /// Active right-drag camera look with the cursor grabbed.
    pub look_grab: Option<crate::game_view::LookGrab>,
    /// True on the frame a right-drag `look_grab` ended (suppresses context menu on release).
    pub look_grab_ended: bool,
    /// Locked grab failed once (e.g. X11): use Confined from then on.
    pub grab_use_confined: bool,
    /// The engine's right-mouse pan is on: a right press the GUI didn't
    /// take holds the mouse until the button comes up (game_view
    /// `update_game_mouse`).
    pub right_pan: bool,
    pub render_state: Option<egui_wgpu::RenderState>,
    pub renderer: Option<Box<Renderer>>,
    pub(crate) automatic_quality: rustudio_render::quality::Automatic,
    pub(crate) quality_frame_at: Option<(rustudio_core::time::Instant, bool)>,
    pub(crate) quality_cpu_ms: f32,
    /// The document's Highlights, kept from its change journal (viewport.rs).
    pub highlight_index: Option<rustudio_core::doc::ClassIndex>,
    /// The document's ForceFields, kept from its change journal (game_view.rs).
    pub forcefield_index: Option<rustudio_core::doc::ClassIndex>,
    /// Accumulated animation clock (seconds) for ForceField visuals in Edit and Play.
    pub forcefield_clock: f32,
    /// ParticleEmitters, Beams and Trails (round 25).
    pub effects: rustudio_render::effects::Effects,
    /// Accumulated dt for `effects` across skipped background-Server render frames.
    pub(crate) effects_accum_dt: f32,
    /// Loaded MeshPart / SpecialMesh geometry.
    pub meshes: rustudio_core::assets::MeshCache,
    pub textures: rustudio_core::assets::TextureCache,
    /// Clothing-template box meshes by body part name.
    pub clothing_meshes: std::collections::HashMap<String, u32>,
    /// The parts inside drawn ViewportFrames (vf_render.rs), drawn by the
    /// same `sync_draws` as the world's, with their own draw cache.
    pub vf_scene: Scene,
    pub vf_draw_cache: crate::game_view::DrawCache,
    pub vf_draws_asset_gen: u64,
    /// Last frame: (loaded meshes drawn, textured parts, decals, clothed body parts).
    pub draw_stats: [usize; 4],
    /// What the renderer holds per part.
    pub draw_cache: crate::game_view::DrawCache,
    /// Bumped whenever a downloaded asset arrives (parts waiting on one are redone).
    pub asset_gen: u64,
    pub draws_asset_gen: u64,
    /// matpack::generation(), wrap::generation(), skin::base_generation(),
    /// and studio_vfs::generation() last seen.
    pub material_gen: u64,
    pub wrap_gen: u64,
    pub skin_gen: u64,
    pub vfs_gen: u64,
    /// Uploaded layered-clothing pieces: (fitting, piece) → (mesh, centre, extent).
    pub wrap_meshes: HashMap<(usize, usize), (u32, glam::Vec3, glam::Vec3)>,
    /// Fitting failures already reported.
    pub wrap_warned: std::collections::HashSet<String>,
    /// Triangles in the drawn voxel terrain.
    pub terrain_tris: usize,
    /// The terrain as last drawn (document id, Terrain, voxels), so an edit
    /// re-meshes only the chunks it changed (round 21).
    pub terrain_drawn: Option<(u64, rbx_dom_weak::types::Ref, rustudio_core::terrain::Voxels)>,
    /// Length + FNV-1a hash of the last decoded `Terrain.SmoothGrid` bytes so
    /// Edit ↔ Play switches with identical terrain skip re-decoding `Voxels`.
    pub terrain_grid_sig: Option<(usize, u64)>,
    /// The shared grid the drawn voxels copy (`rustudio_core::terrain_store`)
    /// and the revision they are at, when the SmoothGrid stands for one.
    pub terrain_shared: Option<(std::sync::Arc<rustudio_core::terrain_store::Shared>, u64)>,
    /// Terrain shader parameters to rebuild (colours, packs arriving), and
    /// the material-pack generation they were built at.
    pub terrain_params_dirty: bool,
    pub terrain_params_gen: u64,
    pub terrain_present: [bool; 23],
    /// Chunks with Grass tops (decoration candidates) and those whose blades
    /// are built.
    pub terrain_grass_chunks: std::collections::HashSet<[i32; 3]>,
    pub terrain_grass_built: std::collections::HashSet<[i32; 3]>,
    pub terrain_grass_density: f32,
    pub terrain_grass_length: f32,
    /// The water look last drawn (WaterColor, WaterTransparency, WaterReflectance).
    pub terrain_water_look: Option<([u8; 3], f32, f32)>,
    /// Terrain water's waves and clearness for the water pass (round 24).
    pub water_waves: rustudio_render::water::WaterLook,
    /// Studio's scene environment probe (env_probe.rs).
    pub env_probe: rustudio_engine::env_probe::EnvProbe,
    /// A brush stroke's voxels, the chunks it touched and whether water may
    /// have changed: drawn next frame without decoding the grid.
    pub terrain_brushed: Option<(rustudio_core::terrain::Voxels, Vec<[i32; 3]>, bool)>,
    /// Coarse terrain levels (a streaming game's distant terrain), drawn
    /// beyond the voxels and never collided with; their changed chunks are
    /// meshed each frame.
    pub terrain_lod: rustudio_core::terrain::LodTerrain,
    /// Coarse terrain chunks meshed elsewhere (the gameplay worker's Game),
    /// to hand to the renderer.
    pub terrain_lod_meshes: Vec<rustudio_core::terrain::LodMesh>,
    /// Local lights, sky faces and the sky-visibility map.
    pub lighting: crate::game_view::LightingState,
    /// The 3D view rendered at this many pixels instead of its panel's
    /// (camera aspect from it; drawn scaled into the panel): self-test
    /// steps that compare with a Studio capture at Studio's view size.
    pub view_render_size: Option<[u32; 2]>,
    /// Extra 3D adornments for this frame (Team Create collaborator camera gizmos).
    pub extra_adorn: Vec<rustudio_render::adorn::AdornDraw>,
    /// Extra Highlight draws for this frame (Team Create collaborator selections).
    pub extra_highlights: Vec<rustudio_render::highlight::HighlightDraw>,
    /// Whether Play Core UI (`CoreGui`: topbar, leaderboard, chat, backpack, …)
    /// is shown (View > Show Core UI; off by default in `--headless` runs).
    pub show_core_gui: bool,
    pub show_wireframe: bool,
    #[cfg(test)]
    pub(crate) force_native_touch: bool,
}

#[cfg(test)]
pub(crate) static TOUCH_VM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Game {
    /// Active native safe-area insets `[left, top, right, bottom]` clamped so
    /// the safe rect stays valid inside `rect`, or `[0.0; 4]` when none are
    /// active (desktop, or when the Device Simulator overrides them).
    pub fn active_native_safe_insets(&self, rect: egui::Rect) -> [f32; 4] {
        if self.device.is_some() || !self.native_touch_mode() || !rect.is_positive() {
            return [0.0; 4];
        }
        let [mut l, mut t, mut r, mut b] = self.native_safe_insets;
        l = if l.is_finite() { l.max(0.0) } else { 0.0 };
        t = if t.is_finite() { t.max(0.0) } else { 0.0 };
        r = if r.is_finite() { r.max(0.0) } else { 0.0 };
        b = if b.is_finite() { b.max(0.0) } else { 0.0 };
        let max_h = (rect.width() - 64.0).max(0.0);
        if l + r > max_h && (l + r) > 0.0 {
            let s = max_h / (l + r);
            l *= s;
            r *= s;
        }
        let max_v = (rect.height() - 64.0).max(0.0);
        if t + b > max_v && (t + b) > 0.0 {
            let s = max_v / (t + b);
            t *= s;
            b *= s;
        }
        [l, t, r, b]
    }

    /// Safe-area rectangle inside `rect` in window/egui points when running on
    /// a real touch device with hardware cutouts (`native_safe_insets`).
    pub fn native_safe_rect(&self, rect: egui::Rect) -> egui::Rect {
        if !rect.is_positive() {
            return rect;
        }
        let [l, t, r, b] = self.active_native_safe_insets(rect);
        egui::Rect::from_min_max(
            egui::pos2(rect.min.x + l, rect.min.y + t),
            egui::pos2(
                (rect.max.x - r).max(rect.min.x + l + 1.0),
                (rect.max.y - b).max(rect.min.y + t + 1.0),
            ),
        )
    }

    /// Camera.ViewportSize: a simulated device's safe area in its points,
    /// else a real touch device's safe area, else the view in window points.
    pub fn script_view_size(&self) -> [f32; 2] {
        match &self.device {
            Some(v) => v.safe_size(),
            None => {
                let r = self.native_safe_rect(self.viewport_rect);
                [r.width(), r.height()]
            }
        }
    }

    /// True when running on a real touch device (mobile web / Android) without
    /// the desktop Device Simulator active.
    pub fn native_touch_mode(&self) -> bool {
        #[cfg(test)]
        if self.device.is_none() && self.force_native_touch {
            return true;
        }
        #[cfg(target_os = "android")]
        if rustudio_core::android_ffi::is_chromeos() && !rustudio_core::rustudio_settings::mobile_ui() {
            return false;
        }
        #[cfg(target_os = "ios")]
        if rustudio_core::ios_ffi::has_hardware_keyboard() {
            return false;
        }
        self.device.is_none()
            && (cfg!(any(target_os = "android", target_os = "ios"))
                || (cfg!(target_arch = "wasm32")
                    && (rustudio_core::rustudio_settings::mobile_ui()
                        || rustudio_core::rustudio_settings::touch_device())))
    }

    /// What the client is told about its device: the simulated device's own
    /// input, else real mobile touch when running on a touch screen, else
    /// Studio's desktop; a key on a phone, or a mouse or key on a console,
    /// turns its keyboard and mouse on until the next touch.
    pub fn device_input(&self) -> rustudio_engine::runtime::ext::DeviceInput {
        use rustudio_core::devices::{DisplaySize, InputFlags, Preferred};
        let mut d = match &self.device {
            Some(v) => v.input(),
            None if self.native_touch_mode() => {
                let w = self.viewport_rect.width().max(1.0);
                let h = self.viewport_rect.height().max(1.0);
                let safe = self.active_native_safe_insets(self.viewport_rect);
                rustudio_engine::runtime::ext::DeviceInput {
                    flags: InputFlags {
                        touch: true,
                        keyboard: false,
                        mouse: false,
                        gamepad: false,
                        ten_foot: false,
                        preferred: Preferred::Touch,
                    },
                    portrait: h > w,
                    screen: [w, h],
                    safe,
                    display_size: if w.min(h) < 600.0 {
                        DisplaySize::Small
                    } else {
                        DisplaySize::Medium
                    },
                    simulated: false,
                    flip: false,
                    id: 0,
                    own_pad: false,
                }
            }
            None => Default::default(),
        };
        if (d.simulated || self.native_touch_mode()) && !(d.flags.keyboard && d.flags.mouse) && self.input_flip != InputFlip::None {
            d.flip = true;
            d.flags.keyboard = true;
            d.flags.mouse = true;
            if self.input_flip == InputFlip::Key || d.flags.preferred == Preferred::Touch {
                d.flags.preferred = Preferred::KeyboardAndMouse;
            }
        }
        if rustudio_engine::mouse_lock::virtual_mouse_active() {
            d.flags.mouse = true;
        }
        // The virtual controller connects a gamepad at once; PreferredInput
        // turns Gamepad with its first key, or at once on a device that
        // already has one (the TV) (measured).
        if self.controller_on {
            let used = self.play.as_ref().is_some_and(|s| s.virtual_pad.used);
            if used || d.flags.gamepad {
                d.flags.preferred = Preferred::Gamepad;
            }
            d.flags.gamepad = true;
        }
        d
    }

    /// Touch mode: Play on a simulated touch device without a mouse (phones,
    /// tablets, the TV), or natively on a real mobile touchscreen.
    pub fn touch_mode(&self) -> bool {
        let sim_touch = self
            .device
            .as_ref()
            .map(|v| v.device.flags())
            .is_some_and(|f| f.touch && !f.mouse);
        (sim_touch || self.native_touch_mode())
            && self.play.as_ref().is_some_and(|s| {
                s.mode == rustudio_engine::runtime::RunMode::Play
                    && s.showing == rustudio_engine::runtime::Side::Client
            })
    }

    /// The device screen's centre and extent in GUI coordinates (the
    /// second finger mirrors about the whole screen's centre, measured).
    pub fn touch_frame(&self) -> Option<(egui::Pos2, egui::Rect)> {
        if let Some(v) = self.device.as_ref() {
            let o = egui::vec2(-v.safe.left, -v.safe.top - mech::GUI_TOP_INSET);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO + o, egui::vec2(v.logical[0], v.logical[1]));
            Some((screen.center(), screen))
        } else if self.native_touch_mode() {
            let [l, t, _, _] = self.active_native_safe_insets(self.viewport_rect);
            let screen = egui::Rect::from_min_size(
                egui::pos2(-l, -t - mech::GUI_TOP_INSET),
                self.viewport_rect.size(),
            );
            Some((screen.center(), screen))
        } else {
            None
        }
    }

    /// A window point in the view as GUI-space coordinates (InputObject /
    /// Mouse positions are below the top bar, from the safe area's corner on
    /// a device): x, y from the view's (or safe area's) top-left.
    pub fn view_xy(&self, p: egui::Pos2) -> [f32; 2] {
        match &self.device {
            Some(v) => {
                let q = v.to_device(p);
                [q.x - v.safe.left, q.y - v.safe.top]
            }
            None => {
                let [l, t, _, _] = self.active_native_safe_insets(self.viewport_rect);
                [p.x - self.viewport_rect.min.x - l, p.y - self.viewport_rect.min.y - t]
            }
        }
    }

    pub fn new(render_state: Option<egui_wgpu::RenderState>) -> Self {
        let mut gpu_name: Option<String> = None;
        let renderer = render_state.as_ref().map(|rs| {
            rustudio_render::gpu_health::watch(&rs.adapter, &rs.device);
            // Weak-GPU mode and the renderer's binding set (gpu_caps.rs),
            // before automatic_quality below takes its first level.
            let caps = rustudio_render::gpu_caps::GpuCaps::of_adapter(&rs.adapter, &rs.device);
            gpu_name = Some(caps.name.clone());
            rustudio_core::rustudio_settings::set_weak_gpu(rustudio_render::gpu_caps::decide_lowend(&caps));
            // The driver's pipeline cache from the last run, before the
            // first pipelines are made (pipeline_cache.rs).
            rustudio_render::pipeline_cache::init(&rs.device, &rs.adapter.get_info(), rustudio_core::assets::cache_dir());
            Renderer::with_caps_boxed(&rs.device, &rs.queue, &caps)
        });
        let automatic_quality = match gpu_name.as_deref() {
            Some(name) => rustudio_render::quality::Automatic::for_gpu(name),
            None => Default::default(),
        };
        Self {
            phys: Default::default(),
            fullscreen: false,
            keep_game_settings: true,
            log_cleared: false,
            log_drained: 0,
            viewport_drawn: false,
            doc: Document::new_place(),
            cam: Camera::default(),
            scene: Scene::default(),
            assets: Default::default(),
            log: Vec::new(),
            account: crate::account::Account::new(),
            play: None,
            edit_audio: Default::default(),
            play_thread: None,
            play_starting: None,
            is_play_worker_game: false,
            teleport_job: None,
            teleport_to: None,
            quiet_stop: false,
            play_origin: None,
            play_input_pose_due: false,
            fixed_dt: None,
            play_rig: None,
            play_shows_client: true,
            allow_multi_window: true,
            game_cursor_hidden: false,
            cursor_log: Vec::new(),
            play_here: None,
            viewport_rect: egui::Rect::NOTHING,
            native_safe_insets: [0.0; 4],
            device: None,
            view_panel: egui::Rect::NOTHING,
            touch: Default::default(),
            touch_gpe: HashMap::new(),
            multi_touch: Default::default(),
            multi_touch_active_frame: false,
            multi_touch_frame_events: Vec::new(),
            hotbar_touch_slot: std::collections::HashMap::new(),
            pending_hotbar_touch_slots: Vec::new(),
            pending_hotbar_slot_moves: Vec::new(),
            hotbar_mouse_drag: None,
            input_flip: InputFlip::None,
            mods_prev: egui::Modifiers::NONE,
            controller_on: false,
            frame_no: 0,
            last_view_draws_frame: u64::MAX,
            snap_move: mech::SNAP_ON_BY_DEFAULT,
            move_inc: mech::MOVE_SNAP,
            snap_rotate: mech::SNAP_ON_BY_DEFAULT,
            rotate_inc: mech::ROTATE_SNAP_DEG,
            local_space: false,
            gui: Default::default(),
            game_grab: None,
            look_grab: None,
            look_grab_ended: false,
            grab_use_confined: !rustudio_engine::mouse_lock::platform_locks(),
            right_pan: false,
            render_state,
            renderer,
            automatic_quality,
            quality_frame_at: None,
            quality_cpu_ms: 0.0,
            highlight_index: None,
            forcefield_index: None,
            forcefield_clock: 0.0,
            effects: Default::default(),
            effects_accum_dt: 0.0,
            meshes: Default::default(),
            textures: Default::default(),
            clothing_meshes: Default::default(),
            vf_scene: Scene::viewport_frames(),
            vf_draw_cache: Default::default(),
            vf_draws_asset_gen: 0,
            draw_stats: [0; 4],
            draw_cache: Default::default(),
            asset_gen: 0,
            draws_asset_gen: 0,
            material_gen: 0,
            wrap_gen: 0,
            skin_gen: 0,
            vfs_gen: 0,
            wrap_meshes: HashMap::new(),
            wrap_warned: Default::default(),
            terrain_tris: 0,
            terrain_drawn: None,
            terrain_grid_sig: None,
            terrain_shared: None,
            terrain_params_dirty: true,
            terrain_params_gen: u64::MAX,
            terrain_present: [false; 23],
            terrain_grass_chunks: Default::default(),
            terrain_grass_built: Default::default(),
            terrain_grass_density: -1.0,
            terrain_grass_length: -1.0,
            terrain_water_look: None,
            water_waves: Default::default(),
            env_probe: Default::default(),
            terrain_brushed: None,
            terrain_lod: Default::default(),
            terrain_lod_meshes: Vec::new(),
            lighting: Default::default(),
            view_render_size: None,
            extra_adorn: Vec::new(),
            extra_highlights: Vec::new(),
            show_core_gui: true,
            show_wireframe: false,
            #[cfg(test)]
            force_native_touch: false,
        }
    }
}

fn timestamp() -> String {
    // Studio's Output timestamp: HH:MM:SS.mmm in local time.
    let ms = rustudio_core::time::SystemTime::now()
        .duration_since(rustudio_core::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let secs = (ms / 1000) as i64;
    let offset = chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.with_timezone(&chrono::Local).offset().local_minus_utc())
        .unwrap_or(0);
    let s = ((ms / 1000) as i64 + offset as i64).rem_euclid(86_400) as u64;
    format!("{:02}:{:02}:{:02}.{:03}", s / 3600, (s / 60) % 60, s % 60, ms % 1000)
}

impl Game {
    pub fn push_log(&mut self, level: Level, text: impl Into<String>) {
        let text = text.into();
        if matches!(level, Level::Warn | Level::Error) {
            eprintln!("[{level:?}] {text}");
            rustudio_core::log::mirror_play_log(level, &text);
        }
        tee_log(&text);
        self.log.push(LogLine {
            at: timestamp(),
            level,
            text,
        });
        self.trim_output();
    }

    pub(crate) fn append_play_output(&mut self, lines: Vec<LogLine>) {
        if !lines.is_empty() {
            self.log.extend(lines);
            self.trim_output();
        }
    }

    fn trim_output(&mut self) {
        // Studio Settings > Output > Maximum Output Lines (5000: past it the
        // oldest fifth goes).
        let max = max_output_lines().clamp(10.0, 1e7) as usize;
        if self.log.len() > max {
            let n = self.log.len() - max - 1 + max / 5;
            self.log.drain(0..n);
            self.log_drained += n;
        }
    }
    pub fn info(&mut self, t: impl Into<String>) {
        self.push_log(Level::Info, t)
    }
    /// While the client of a Play session is shown: this frame's key presses
    /// go to the game (UserInputService, the hotbar, the in-game menu) and
    /// are taken out of the input so no editor shortcut sees them. Shared by
    /// the editor and the no-UI mode (`--no-ui`), where Escape also reaches
    /// the game's scripts (gameProcessedEvent true) as well as opening the
    /// menu, and no editor shortcut (F5, Shift+F5, F8) comes first.
    pub fn game_keys(&mut self, ctx: &egui::Context, no_ui: bool) {
        if self.play_game_input() {
            let core_scripts = self.play.as_ref().is_some_and(|s| s.game.core_scripts_active);
            let esc = ctx.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key { key: Key::Escape, pressed: true, repeat: false, .. }
                    )
                })
            });
            // When a TextBox is focused, Escape blurs the TextBox instead of
            // toggling the Roblox in-game menu.
            let textbox_focused = self.gui.focus.is_some();
            if esc && !core_scripts && !textbox_focused && self.show_core_gui {
                if crate::emote_wheel::is_open() {
                    crate::emote_wheel::close();
                } else {
                    self.toggle_game_menu();
                }
            }
            // Presses this frame: a tap pressed and released within one frame
            // never shows in keys_down, yet scripts must see it. The key
            // positions are physical, like Roblox's KeyCodes (src/keys.rs).
            // (When CoreScripts run and no TextBox is focused, Escape goes to
            // the client runtime so SettingsHub's ContextActionService handles it.
            // Not while Core UI is hidden: SettingsHub would open unseen and its
            // RbxSettingsHubStopCharacter binding would hold the character.)
            let taps: Vec<Key> = ctx.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::Key {
                            key,
                            physical_key,
                            pressed: true,
                            repeat: false,
                            ..
                        } if (core_scripts && !textbox_focused && self.show_core_gui) || physical_key.unwrap_or(*key) != Key::Escape => {
                            Some(physical_key.unwrap_or(*key))
                        }
                        _ => None,
                    })
                    .collect()
            });
            // A key on a simulated device without a keyboard gives it one
            // until the next touch (measured in Studio's simulator), LeftAlt
            // too: pressing it for a pinch flips the phone to keyboard and
            // mouse until the fingers come down (measured).
            // (The virtual controller takes every key while it's on.)
            let mods = ctx.input(|i| i.modifiers);
            let pressed = |on: bool, was: bool| on && !was;
            let mod_down = pressed(mods.alt, self.mods_prev.alt) || pressed(mods.shift, self.mods_prev.shift) || pressed(mods.ctrl, self.mods_prev.ctrl);
            self.mods_prev = mods;
            let can_flip = self.device.as_ref().is_some_and(|v| !v.device.flags().keyboard)
                || self.native_touch_mode();
            if (!taps.is_empty() || mod_down) && !self.controller_on && can_flip {
                self.input_flip = InputFlip::Key;
            }
            // The open menu takes the keys (R, L); the game hears none.
            if core_scripts || !self.game_menu_keys(&taps) {
                // (A focused TextBox has them: game-processed, Enter included.)
                let processed = self.gui.focus.is_some();
                if let Some(s) = self.play.as_mut() {
                    if !processed && !core_scripts && !self.controller_on {
                        s.game.hotbar_taps.extend(taps.iter().copied());
                    }
                    s.game.key_taps.extend(taps.into_iter().map(|k| (k, processed)));
                }
            }
            // No UI: the menu has Escape first, and UserInputService hears it
            // too, as processed (play_tick lets it past the open menu).
            if esc && no_ui && !core_scripts {
                if let Some(s) = self.play.as_mut() {
                    s.game.key_taps.push((Key::Escape, true));
                }
            }
            ctx.input_mut(|i| {
                i.events.retain(
                    |e| !matches!(e, egui::Event::Key { modifiers, .. } if modifiers.is_none()),
                );
            });
        }
    }
    pub fn warn(&mut self, text: impl Into<String>) {
        self.push_log(Level::Warn, text);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push_log(Level::Error, text);
    }
}

impl Game {
    /// Puts the avatar's clothing, face and accessories on a new character
    /// (server DataModel; they replicate like any other instances). The look
    /// is the person's session avatar; the placement is avatar's
    /// (crates/rustudio-engine/src/avatar.rs, engine code, which cannot hold an `impl Game`).
    pub fn dress_character(&mut self, model: Ref) {
        let Some(look) = self.account.avatar().cloned() else {
            return;
        };
        rustudio_engine::avatar::dress(&mut self.doc, model, &look);
    }
}

type OutputLimit = fn() -> f64;
static OUTPUT_LIMIT: std::sync::OnceLock<OutputLimit> = std::sync::OnceLock::new();

pub fn install_output_limit(limit: OutputLimit) {
    let _ = OUTPUT_LIMIT.set(limit);
}

fn max_output_lines() -> f64 {
    OUTPUT_LIMIT.get().map_or(5000.0, |limit| limit())
}

/// The Studio services a play session can call. A standalone session uses
/// the defaults, with no plug-ins or editor chrome.
pub trait GameHost {
    /// Session services that can run on a gameplay worker. The editor
    /// supplies detached plugin load specifications and a UI publication sink.
    fn play_worker_host(&self) -> Box<dyn GameHost + Send> {
        Box::new(())
    }
    fn capture_play_ui(&mut self, _game: &mut Game) -> Option<Box<dyn FnOnce() + Send>> {
        None
    }
    fn document_changed(&mut self, _doc: &Document) {}
    fn load_plugins(&mut self, _runtime: &rustudio_engine::runtime::Runtime) {}
    fn unload_plugins(&mut self, _runtime: &rustudio_engine::runtime::Runtime) {}
    fn plugin_pins(&self, _lua: &mlua::Lua) -> std::collections::HashSet<Ref> {
        Default::default()
    }
    fn keep_play_layout(
        &self,
        _old: &HashMap<Ref, rustudio_engine::gui::GuiBox>,
        _new: &mut HashMap<Ref, rustudio_engine::gui::GuiBox>,
    ) {}
    fn end_test(&mut self, value: String, log: &[LogLine]) {
        rustudio_engine::runtime::domains::testing::report_test_run(&value, log);
    }
}

impl GameHost for () {}

impl Game {
    pub fn poll_assets(&mut self) {
        for (err, m) in rustudio_core::studio_content::take_messages() {
            if err { self.error(m) } else { self.info(m) }
        }
        self.assets.set_client(self.account.shared_client());
        // --fixed-dt: last frame's downloads land now, not whenever (crates/rustudio-core/src/sim_clock.rs).
        if rustudio_core::sim_clock::on() {
            self.assets.wait_pending(std::time::Duration::from_secs(60));
        }
        let done = self.assets.poll();
        // (finished decodes, composites and mesh parses from the workers:
        // the parts waiting on them are redone)
        if self.textures.poll_decoded() | self.meshes.poll() {
            self.asset_gen += 1;
        }
        if rustudio_core::load_trace::on() {
            let (pending, loaded) = self.textures.counts();
            rustudio_core::load_trace::assets(self.meshes.count(), pending, loaded);
        }
        // (the memory a load's decodes and downloads freed goes back to the
        // system once it settles: crates/rustudio-core/src/heap.rs)
        rustudio_core::heap::settle(self.textures.counts().0 > 0 || !done.is_empty());
        if !done.is_empty() {
            self.meshes.retry(&done);
            self.textures.retry(&done);
            self.asset_gen += 1;
        }
        // Material texture packs load on their own threads.
        let mat_gen = rustudio_render::matpack::generation();
        if mat_gen != self.material_gen {
            self.material_gen = mat_gen;
            self.asset_gen += 1;
        }
        let wrap_gen = rustudio_render::wrap::generation();
        if wrap_gen != self.wrap_gen {
            self.wrap_gen = wrap_gen;
            self.asset_gen += 1;
        }
        // Web Studio background packs (`studio-extra`, `studio-coreui`, CDN zips)
        // stream files into the in-memory VFS after frame 1.
        let vfs_gen = rustudio_core::studio_vfs::generation();
        if vfs_gen != self.vfs_gen {
            self.vfs_gen = vfs_gen;
            self.meshes.retry_local();
            self.textures.retry_local();
            self.asset_gen += 1;
        }
        for msg in std::mem::take(&mut self.assets.messages) {
            self.info(msg);
        }
        for (level, text) in self.account.poll() {
            self.push_log(level, text);
        }
    }

    pub fn play_step(&self, dt: f32) -> f32 {
        #[allow(unused_mut)]
        let mut step = self.fixed_dt.unwrap_or_else(|| crate::run_harness::frame_grid(dt));
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(fixed) = self.fixed_dt.filter(|_| std::env::var_os("RUSTUDIO_GAME_CLOCK").is_some()) {
            step += rustudio_engine::runtime::take_game_clock_spent(1.0 / fixed);
        }
        step
    }
}

/// Navigation only changes the focus point. Keep the orientation entered in
/// Properties or set by a plugin when mirroring the viewport to the document.
pub fn set_camera_focus_position(camera: &mut rbx_dom_weak::Instance, position: Vec3) {
    let key = rbx_dom_weak::ustr("Focus");
    let mut focus = match camera.properties.get(&key) {
        Some(Variant::CFrame(cf)) => *cf,
        _ => rbx_dom_weak::types::CFrame::identity(),
    };
    focus.position = rustudio_core::math::rv3(position);
    camera.properties.insert(key, Variant::CFrame(focus));
}

impl Game {
    pub fn use_saved_camera(&mut self) -> bool {
        let Some(ws) = self.doc.workspace() else {
            return false;
        };
        let cam = match self.doc.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(r)) if self.doc.exists(r) => Some(r),
            _ => self.doc.find_child(ws, "Camera"),
        };
        let Some(xf) = cam.and_then(|c| rustudio_render::scene::xform_of(&self.doc, c)) else {
            return false;
        };
        // The origin is a valid position entered in Camera properties.
        if !xf.pos.is_finite() || !xf.rot.is_finite() {
            return false;
        }
        let look = -xf.rot.z_axis;
        let focus = cam.and_then(|c| match self.doc.prop(c, "Focus") {
            Some(Variant::CFrame(f)) => Some(rustudio_core::math::v3(f.position)),
            _ => None,
        });
        self.cam = Camera {
            mode: self.cam.mode,
            ..Camera::default()
        };
        self.cam.pos = xf.pos;
        self.cam.set_rotation(xf.rot);
        self.cam.focus = focus
            .filter(|f| f.is_finite())
            .unwrap_or(xf.pos + look * 20.0);
        if let Some(fov) = cam.and_then(|c| rustudio_core::doc::f32_of(self.doc.prop(c, "FieldOfView"))) {
            if fov.is_finite() && (1.0..=120.0).contains(&fov) {
                self.cam.fov_deg = fov;
            }
        }
        true
    }

    /// Applies a persisted camera pose (e.g. from local per-place camera state)
    /// and mirrors it onto `Workspace.CurrentCamera` without marking the
    /// document dirty.
    pub fn apply_saved_camera_pose(
        &mut self,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
        focus: Vec3,
        fov_deg: f32,
    ) -> bool {
        if !pos.is_finite() || !yaw.is_finite() || !pitch.is_finite() || !focus.is_finite() {
            return false;
        }
        let max_pitch = 89.5_f32.to_radians();
        self.cam = Camera {
            mode: self.cam.mode,
            ..Camera::default()
        };
        self.cam.pos = pos;
        self.cam.yaw = yaw;
        self.cam.pitch = pitch.clamp(-max_pitch, max_pitch);
        self.cam.focus = focus;
        if fov_deg.is_finite() && (1.0..=120.0).contains(&fov_deg) {
            self.cam.fov_deg = fov_deg;
        }
        self.sync_camera_to_doc();
        true
    }

    /// Writes the current editor viewport camera into `Workspace.CurrentCamera`
    /// (`CFrame`, `Focus`, `FieldOfView`) without bumping `doc.revision` or
    /// recording undo/Team Create edits.
    pub fn sync_camera_to_doc(&mut self) {
        if self.play.is_some() || self.doc.kind != doc::DocKind::Place {
            return;
        }
        let Some(cam_ref) = self.doc.ensure_current_camera() else {
            return;
        };
        let c = &self.cam;
        if !c.pos.is_finite() || !c.focus.is_finite() {
            return;
        }
        let rot = glam::Mat3::from_cols(c.right(), c.up(), -c.forward());
        let cf = rustudio_core::math::Xform { pos: c.pos, rot }.to_cframe();
        if let Some(inst) = self.doc.dom.get_by_ref_mut(cam_ref) {
            inst.properties
                .insert(rbx_dom_weak::ustr("CFrame"), Variant::CFrame(cf));
            set_camera_focus_position(inst, c.focus);
            if c.fov_deg.is_finite() && (1.0..=120.0).contains(&c.fov_deg) {
                inst.properties
                    .insert(rbx_dom_weak::ustr("FieldOfView"), Variant::Float32(c.fov_deg));
            }
        }
    }
}

impl Game {
    pub fn frame_all(&mut self) {
        self.scene.sync(&mut self.doc);
        let centers: Vec<Vec3> = self
            .scene
            .parts
            .iter()
            .filter(|p| p.size.max_element() <= 200.0 && p.xf.pos.is_finite())
            .map(|p| p.xf.pos)
            .collect();
        self.cam = Camera {
            mode: self.cam.mode,
            ..Camera::default()
        };
        if centers.is_empty() {
            return;
        }
        let quantile = |axis: usize, q: f32| {
            let mut v: Vec<f32> = centers.iter().map(|c| c[axis]).collect();
            v.sort_by(f32::total_cmp);
            v[((v.len() - 1) as f32 * q).round() as usize]
        };
        let lo = Vec3::new(quantile(0, 0.1), quantile(1, 0.1), quantile(2, 0.1));
        let hi = Vec3::new(quantile(0, 0.9), quantile(1, 0.9), quantile(2, 0.9));
        self.cam.frame(
            (lo + hi) * 0.5,
            ((hi - lo).length() * 0.5).clamp(8.0, 2000.0),
        );
    }

    /// Drops per-place GPU and CPU caches (part textures, material texture
    /// arrays, mesh pool slabs, terrain chunks/voxels, lighting/skybox state,
    /// skinning slots, and geometry/collision/audio caches) when switching to
    /// another place, then returns freed heap pages to the OS.
    pub fn reset_place_caches(&mut self) {
        rustudio_render::render_thread::wait();
        if self.play.is_none() {
            if let (Some(renderer), Some(rs)) = (self.renderer.as_mut(), self.render_state.as_ref()) {
                renderer.reset_for_new_place(rs);
            }
        }
        self.scene = Scene::default();
        self.draw_cache = Default::default();
        self.vf_scene = Scene::viewport_frames();
        self.vf_draw_cache = Default::default();
        self.vf_draws_asset_gen = 0;
        self.draws_asset_gen = 0;
        self.draw_stats = [0; 4];
        self.clothing_meshes.clear();
        self.wrap_meshes.clear();
        self.wrap_warned.clear();
        self.meshes = Default::default();
        self.textures = Default::default();
        self.highlight_index = None;
        self.forcefield_index = None;
        self.effects = Default::default();
        self.terrain_tris = 0;
        self.terrain_drawn = None;
        self.terrain_grid_sig = None;
        self.terrain_shared = None;
        self.terrain_params_dirty = true;
        self.terrain_params_gen = u64::MAX;
        self.terrain_present = [false; 23];
        self.terrain_grass_chunks.clear();
        self.terrain_grass_built.clear();
        self.terrain_grass_density = -1.0;
        self.terrain_grass_length = -1.0;
        self.terrain_water_look = None;
        self.terrain_brushed = None;
        self.terrain_lod = Default::default();
        self.terrain_lod_meshes.clear();
        self.env_probe = Default::default();
        self.lighting.reset_for_new_place();

        rustudio_core::assets::clear_mesh_triangles_cache();
        rustudio_core::mesh_bvh::clear_cache();
        rustudio_physics::physics::clear_caches();
        rustudio_engine::gui::clear_measured_cache();
        rustudio_engine::runtime::domains::media::clear_pcm_cache();

        // Compact optional GUI/WorldGui/PostFx caches for the previous place
        // and clear any transient OS memory-pressure step-down latch.
        rustudio_render::gpu_health::clear_memory_pressure();
        rustudio_render::gpu_health::bump_pressure_epoch();

        // On memory-constrained platforms, drop raw in-memory asset byte
        // copies too (they reload fast from local disk cache / studio_vfs).
        #[cfg(any(target_os = "ios", target_os = "android", target_arch = "wasm32"))]
        self.assets.trim_memory();

        rustudio_core::heap::trim();
    }

    /// Compact one-line subsystem memory breakdown for iOS Jetsam diagnostics.
    pub fn memory_detail(&self) -> String {
        let render = self
            .renderer
            .as_ref()
            .map(|r| r.memory_summary())
            .unwrap_or_else(|| "no_renderer".to_string());
        let (tex_q, tex_total) = self.textures.counts();
        let (mesh_q, mesh_total) = self.meshes.counts();
        let voxels_chunks = self
            .terrain_drawn
            .as_ref()
            .map_or(0, |(_, _, v)| v.chunk_count());
        // Each 32^3 voxel chunk holds 32 KiB mat + 32 KiB occ (+ optional water).
        let voxels_mib = (voxels_chunks * 64) >> 10;
        let tris_mib = rustudio_core::assets::mesh_triangles_bytes() >> 20;
        let (col_q, col_n) = rustudio_physics::collision::stats();
        let (pcm_bytes, pcm_n) = rustudio_engine::runtime::domains::media::pcm_cache_stats();
        let q_lvl = self.automatic_quality.profile().level();
        let cpu_ms = self.quality_cpu_ms;
        let (lua_s, lua_c) = self
            .play
            .as_ref()
            .map_or((0usize, 0usize), |s| s.lua_memory_bytes());
        let (c_orph, c_dest, c_slots, c_phys) = self
            .play
            .as_ref()
            .map_or((0, 0, 0, 0), |s| s.play_diag_counts());
        format!(
            "q=L{} cpu={:.1}ms {render} | assets={}MiB tex_px={}MiB(q={}/{}) mesh(q={}/{}) tris={}MiB col=({}/{}) pcm={}MiB({}) lua=({}+{}MiB) cli=(orph={},dest={},slots={},phys={}) voxels={}MiB({}) scene_parts={}",
            q_lvl,
            cpu_ms,
            self.assets.memory_bytes() >> 20,
            self.textures.pixels_bytes() >> 20,
            tex_q,
            tex_total,
            mesh_q,
            mesh_total,
            tris_mib,
            col_q,
            col_n,
            pcm_bytes >> 20,
            pcm_n,
            lua_s >> 20,
            lua_c >> 20,
            c_orph,
            c_dest,
            c_slots,
            c_phys,
            voxels_mib,
            voxels_chunks,
            self.scene.parts.len(),
        )
    }
}

pub fn build_demo_parts(doc: &mut Document) -> Ref {
        let ws = doc.default_parent();
        let parts: [(&str, u32, [f32; 3], [f32; 3], [u8; 3]); 6] = [
            (
                "Tower",
                1,
                [-14.0, 6.0, -10.0],
                [6.0, 12.0, 6.0],
                [196, 112, 70],
            ),
            (
                "Ball",
                0,
                [-4.0, 2.0, -4.0],
                [4.0, 4.0, 4.0],
                [80, 160, 220],
            ),
            (
                "Pipe",
                2,
                [8.0, 1.5, -8.0],
                [10.0, 3.0, 3.0],
                [110, 190, 120],
            ),
            ("Step", 1, [10.0, 0.5, 4.0], [8.0, 1.0, 8.0], [230, 200, 90]),
            (
                "Bridge",
                1,
                [-2.0, 8.0, -18.0],
                [24.0, 1.0, 4.0],
                [150, 150, 165],
            ),
            ("Lamp", 1, [3.0, 3.0, 6.0], [1.0, 6.0, 1.0], [250, 240, 220]),
        ];
        let mut last = Ref::none();
        for (name, shape, p, s, c) in parts {
            let r = doc.insert(
                ws,
                doc::new_part(name, shape, Vec3::from(p), Vec3::from(s), c),
            );
            last = if name == "Ball" { r } else { last };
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
        let model = doc
            .insert(ws, InstanceBuilder::new("Model").with_name("Statue"));
        doc.insert(
            model,
            InstanceBuilder::new("MeshPart")
                .with_name("StatueMesh")
                .with_property("Anchored", true)
                .with_property("Size", rbx_dom_weak::types::Vector3::new(4.0, 7.0, 4.0))
                .with_property(
                    "CFrame",
                    rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(18.0, 4.5, -14.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    ),
                )
                .with_property(
                    "Color",
                    rbx_dom_weak::types::Color3uint8::new(170, 140, 210),
                ),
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
        .with_property("Transparency", 0.5f32);
        doc.insert(ws, glass);
        let neon = doc::new_part(
            "NeonStrip",
            1,
            Vec3::new(3.0, 6.25, 6.0),
            Vec3::new(2.0, 0.5, 2.0),
            [255, 120, 60],
        )
        .with_property("Material", rbx_dom_weak::types::Enum::from_u32(288));
        doc.insert(ws, neon);
        let sp = doc.find_child(ws, "Script");
        if sp.is_none() {
            let sss = doc
                .find_child(doc.dom.root_ref(), "ServerScriptService")
                .unwrap_or(ws);
            doc.insert(
                sss,
                InstanceBuilder::new("Script")
                    .with_name("Main")
                    .with_property("Source", "print(\"Hello from rustudio\")\n".to_string()),
            );
        }
        last
}

#[cfg(test)]
mod native_safe_inset_tests {
    use super::*;

    #[test]
    fn native_touch_safe_insets_adjust_viewport_device_and_roundtrip_coords() {
        let mut g = Game::new(None);
        g.force_native_touch = true;
        g.viewport_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(393.0, 852.0));
        g.native_safe_insets = [0.0, 59.0, 0.0, 34.0];

        assert_eq!(g.script_view_size(), [393.0, 759.0]);
        let dev = g.device_input();
        assert_eq!(dev.screen, [393.0, 852.0]);
        assert_eq!(dev.safe, [0.0, 59.0, 0.0, 34.0]);

        let safe = g.native_safe_rect(g.viewport_rect);
        assert_eq!(safe.min, egui::pos2(0.0, 59.0));
        assert_eq!(safe.max, egui::pos2(393.0, 818.0));

        // Window point inside the safe area round-trips through GUI coordinates
        // (below the 58 px Roblox topbar) back to the exact same window point.
        let win = egui::pos2(120.0, 150.0);
        let xy = g.view_xy(win);
        assert_eq!(xy, [120.0, 91.0]);
        let gpos = egui::pos2(xy[0], xy[1] - mech::GUI_TOP_INSET);
        assert_eq!(g.gui_pos_to_window(gpos), win);

        // Touch frame spans the whole screen offset by (-left, -top - GUI_TOP_INSET).
        let (_, tscreen) = g.touch_frame().expect("native touch frame");
        assert_eq!(tscreen.min, egui::pos2(0.0, -59.0 - mech::GUI_TOP_INSET));
        assert_eq!(tscreen.size(), egui::vec2(393.0, 852.0));

        // Desktop (non-native touch) ignores native_safe_insets.
        g.force_native_touch = false;
        assert_eq!(g.active_native_safe_insets(g.viewport_rect), [0.0; 4]);
        assert_eq!(g.script_view_size(), [393.0, 852.0]);
    }

    #[test]
    fn saved_camera_keeps_origin_roll_and_nearby_focus() {
        let mut game = Game::new(None);
        game.doc = doc::Document::new_place();
        let camera = game.doc.ensure_current_camera().unwrap();
        let default = rustudio_render::scene::xform_of(&game.doc, camera).unwrap();
        assert!(game.use_saved_camera());
        assert_eq!(game.cam.pos, default.pos);
        game.cam.pos = Vec3::ZERO;
        game.cam.focus = Vec3::X * 0.1;
        let rotation = glam::Mat3::from_rotation_z(0.6);
        game.cam.set_rotation(rotation);
        game.sync_camera_to_doc();
        let bytes = game.doc.encode_all(false).unwrap();
        game.doc = doc::Document::from_place_bytes(&bytes, "camera.rbxl".into()).unwrap();
        game.cam = Camera::default();
        assert!(game.use_saved_camera());
        assert_eq!(game.cam.pos, Vec3::ZERO);
        assert_eq!(game.cam.focus, Vec3::X * 0.1);
        assert!(game.cam.right().abs_diff_eq(rotation.x_axis, 1e-5));
    }

    #[test]
    fn sync_camera_to_doc_roundtrips_binary_and_xml_without_dirtying_doc() {
        for xml in [false, true] {
            let mut g = Game::new(None);
            g.doc = doc::Document::new_place();
            let rev_before = g.doc.revision;
            assert!(!g.doc.dirty());

            g.cam.pos = Vec3::new(42.5, 18.25, -91.0);
            g.cam.yaw = 0.75;
            g.cam.pitch = -0.35;
            g.cam.focus = Vec3::new(10.0, 2.0, -40.0);
            g.cam.fov_deg = 62.5;
            let expected_forward = g.cam.forward();

            g.sync_camera_to_doc();
            assert_eq!(g.doc.revision, rev_before);
            assert!(!g.doc.dirty());

            let bytes = g.doc.encode_all(xml).expect("encode place");
            let loaded = doc::Document::from_place_bytes(
                &bytes,
                if xml { "cam.rbxlx" } else { "cam.rbxl" }.into(),
            )
            .expect("decode place");

            let mut g2 = Game::new(None);
            g2.doc = loaded;
            assert!(g2.use_saved_camera(), "xml={xml}: expected saved camera");
            assert!((g2.cam.pos - Vec3::new(42.5, 18.25, -91.0)).length() < 1e-3);
            assert!((g2.cam.forward() - expected_forward).length() < 1e-3);
            assert!((g2.cam.focus - Vec3::new(10.0, 2.0, -40.0)).length() < 1e-3);
            assert!((g2.cam.fov_deg - 62.5).abs() < 1e-3);
        }
    }

    #[test]
    fn apply_saved_camera_pose_rejects_non_finite_and_updates_current_camera() {
        let mut g = Game::new(None);
        g.doc = doc::Document::new_place();
        assert!(!g.apply_saved_camera_pose(
            Vec3::new(f32::NAN, 0.0, 0.0),
            0.0,
            0.0,
            Vec3::ZERO,
            70.0
        ));

        assert!(g.apply_saved_camera_pose(
            Vec3::new(-12.0, 34.0, 56.0),
            -1.1,
            0.25,
            Vec3::new(0.0, 10.0, 0.0),
            55.0
        ));
        assert!((g.cam.pos - Vec3::new(-12.0, 34.0, 56.0)).length() < 1e-4);
        assert!((g.cam.fov_deg - 55.0).abs() < 1e-4);
        assert!(!g.doc.dirty());

        let ws = g.doc.workspace().unwrap();
        let cam_ref = match g.doc.prop(ws, "CurrentCamera") {
            Some(Variant::Ref(r)) => r,
            other => panic!("expected CurrentCamera ref, got {other:?}"),
        };
        let xf = rustudio_render::scene::xform_of(&g.doc, cam_ref).expect("Camera CFrame");
        assert!((xf.pos - Vec3::new(-12.0, 34.0, 56.0)).length() < 1e-3);
    }

    #[test]
    fn native_touch_mode_allows_keyboard_input_flip() {
        let _touch_guard = TOUCH_VM_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = Game::new(None);
        g.force_native_touch = true;
        g.viewport_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        assert!(g.native_touch_mode());
        let d0 = g.device_input();
        assert!(d0.flags.touch && !d0.flags.keyboard);

        g.input_flip = InputFlip::Key;
        let d1 = g.device_input();
        assert!(d1.flip);
        assert!(d1.flags.keyboard && d1.flags.mouse);
        assert_eq!(d1.flags.preferred, rustudio_core::devices::Preferred::KeyboardAndMouse);
    }
}
