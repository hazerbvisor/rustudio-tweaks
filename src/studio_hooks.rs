//! Installs Studio's plugin API, settings, gap telemetry and Output limit.
//! Call [`install`] before constructing a Game or creating an engine runtime
//! for Studio. Engine-only hosts use the built-in domain tables.

use std::sync::Once;

/// Installs every studio hook in the engine (idempotent).
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // The plugin API domain (src/plugin_host/api.rs).
        crate::plugin_host::api::install_domain();
        crate::studio_settings::install_hooks();
        rustudio_core::telemetry::install_engine_tables(
            crate::engine_tables::ENGINE_READS,
            crate::engine_tables::ENGINE_FIRES,
        );
        crate::game::install_output_limit(|| crate::studio_settings::studio("Maximum Output Lines", 5000.0));
    });
}

/// Creates an engine runtime with Studio's services installed.
pub fn new_runtime() -> Result<Runtime, String> {
    install();
    Runtime::new()
}

use std::collections::{HashMap, HashSet};

use rbx_dom_weak::types::Ref;
use rustudio_core::{doc::Document, log::LogLine};
use rustudio_engine::{gui::GuiBox, runtime::{RunMode, Runtime, Side}};

use crate::{
    app::{Editor, Harness},
    explorer::ExplorerState,
    game::GameHost,
    plugin_host::{PlaytestCompletion, PluginHost},
    viewport::GizmoDrag,
};

/// Borrows the Studio state a Game transition can affect.
struct StudioGameHost<'a> {
    plugins: &'a mut PluginHost,
    explorer: &'a mut ExplorerState,
    drag: &'a mut Option<GizmoDrag>,
    harness: &'a mut Harness,
}

impl GameHost for StudioGameHost<'_> {
    fn play_worker_host(&self) -> Box<dyn GameHost + Send> {
        Box::new(self.plugins.play_worker_plugins())
    }

    fn document_changed(&mut self, doc: &Document) {
        self.explorer.expand_defaults(doc);
        *self.drag = None;
    }

    fn load_plugins(&mut self, runtime: &Runtime) {
        if let Some((args, _)) = &self.plugins.playtest {
            if let Err(err) = rustudio_engine::runtime::domains::testing::set_test_args(&runtime.lua, args) {
                if let Some(mut world) = runtime.world_mut() {
                    world.output.push((rustudio_core::log::Level::Error, err.to_string()));
                }
            }
        }
        self.plugins.load_into_play(runtime);
    }

    fn unload_plugins(&mut self, runtime: &Runtime) {
        self.plugins.unload_from_play(runtime);
    }

    fn plugin_pins(&self, lua: &mlua::Lua) -> HashSet<Ref> {
        crate::plugin_host::vm::pinned(lua)
    }

    fn keep_play_layout(&self, old: &HashMap<Ref, GuiBox>, new: &mut HashMap<Ref, GuiBox>) {
        crate::plugin_host::widgets_ui::keep_play_layout(old, new);
    }

    fn end_test(&mut self, value: String, log: &[LogLine]) {
        if let Some((_, completion)) = self.plugins.playtest.take() {
            let _ = completion.set(Ok(value));
            return;
        }
        if self.harness.run.ends_on_end_test() {
            self.harness.run.end_value = Some(value);
        } else {
            rustudio_engine::runtime::domains::testing::report_test_run(&value, log);
        }
    }
}

impl Editor {
    fn with_game_host(&mut self, play: impl FnOnce(&mut crate::game::Game, &mut dyn GameHost)) {
        let mut host = StudioGameHost {
            plugins: &mut self.plugins,
            explorer: &mut self.explorer,
            drag: &mut self.drag,
            harness: &mut self.harness,
        };
        play(&mut self.game, &mut host);
        self.flush_output_changes();
    }

    /// Advances a non-blocking background Play startup (if any). Returns `true`
    /// while Play is still starting up.
    pub fn poll_play_start(&mut self) -> bool {
        if !self.game.is_play_starting() {
            return false;
        }
        let mut still_starting = false;
        self.with_game_host(|game, host| {
            still_starting = game.poll_play_start(host);
        });
        still_starting
    }

    pub fn start_play(&mut self, mode: RunMode) {
        if self.game.is_playing() || self.game.is_play_starting() {
            return;
        }
        if self.defer_play_until_loaded(mode) {
            return;
        }
        // (a teleport's new session keeps the Output, as Studio's does)
        let teleport = self.game.teleport_to.as_ref().map(|t| t.place_id);
        let clear_output = teleport.is_none()
            && self.harness.plain()
            && rustudio_core::rustudio_settings::studio_flag("Studio", "Clear Output On Start", true);
        if let Some(place) = teleport {
            // Asset delivery answers for the place being played.
            rustudio_account::session::set_place_context(place);
        }
        let live_ids = self.live_team_create_ids();
        self.game.keep_game_settings = self.harness.keeps_game_settings();
        // Deterministic editor self-tests inspect intermediate VM state.
        let threaded = self.game.use_gameplay_worker() && self.harness.selftest.is_none();
        let async_start = threaded && self.harness.plain() && self.game.fixed_dt.is_none();
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            self.game.textures.evict_all_loose();
            self.game.assets.trim_memory();
        }
        self.flush_pending_asset_retries_for_play();
        if mode == RunMode::Play && self.harness.plain() {
            self.game
                .account
                .refresh_avatar_if_stale(std::time::Duration::from_secs(15));
            #[cfg(not(target_arch = "wasm32"))]
            if rustudio_core::default_scripts::studio_dir().is_none() {
                rustudio_core::studio_content::spawn_background_install_if_missing();
            }
        }
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        self.with_game_host(|game, host| {
            if async_start {
                game.start_play_threaded_async(mode, host, clear_output, live_ids);
            } else if threaded {
                game.start_play_threaded(mode, host, clear_output, live_ids);
            } else {
                game.start_play(mode, host, clear_output, live_ids);
            }
        });
    }

    pub fn start_play_multi(&mut self, client_count: usize) {
        if self.game.is_playing() || self.game.is_play_starting() {
            return;
        }
        if self.defer_play_until_loaded(RunMode::Play) {
            return;
        }
        let clear_output = self.harness.plain()
            && rustudio_core::rustudio_settings::studio_flag("Studio", "Clear Output On Start", true);
        let live_ids = self.live_team_create_ids();
        self.game.keep_game_settings = self.harness.keeps_game_settings();
        self.game.allow_multi_window = !self.harness.run.no_ui;
        let threaded = self.game.use_gameplay_worker() && self.harness.selftest.is_none();
        let async_start = threaded && self.harness.plain() && self.game.fixed_dt.is_none();
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            self.game.textures.evict_all_loose();
            self.game.assets.trim_memory();
        }
        self.flush_pending_asset_retries_for_play();
        if self.harness.plain() {
            self.game
                .account
                .refresh_avatar_if_stale(std::time::Duration::from_secs(15));
        }
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        let count = client_count.min(8);
        let default_hq = self.ui.play_clients_default_hq;
        self.with_game_host(|game, host| {
            if async_start {
                game.start_play_multi_threaded_async(count, host, clear_output, live_ids, default_hq);
                return;
            } else if threaded {
                game.start_play_multi_threaded(count, host, clear_output, live_ids);
            } else {
                game.start_play_multi(count, host, clear_output, live_ids);
            }
            if let Some(s) = game.play.as_mut() {
                s.default_full_quality = default_hq;
                if default_hq {
                    s.server_full_quality = true;
                    for w in &mut s.client_windows {
                        w.full_quality = true;
                    }
                }
            }
        });
    }

    pub fn add_play_client(&mut self) -> Option<usize> {
        let mut added = None;
        let default_hq = self.ui.play_clients_default_hq;
        self.with_game_host(|game, host| {
            if let Some(s) = game.play.as_mut() {
                s.default_full_quality = default_hq;
            }
            added = game.add_play_client(host);
            if let (Some(idx), Some(s)) = (added, game.play.as_mut()) {
                if let Some(w) = s.client_windows.get_mut(idx) {
                    w.full_quality = default_hq;
                }
            }
        });
        added
    }

    pub fn remove_play_client(&mut self, idx: usize) -> bool {
        let mut removed = false;
        self.with_game_host(|game, host| {
            removed = game.remove_play_client(idx, host);
        });
        removed
    }

    pub(crate) fn start_plugin_playtest(&mut self, mode: RunMode, args: String, completion: PlaytestCompletion) {
        if self.game.is_playing() || self.plugins.playtest.is_some() {
            let _ = completion.set(Err("A playtest is already running".into()));
            return;
        }
        if self.place_loading() {
            let _ = completion.set(Err("The place is still loading".into()));
            return;
        }
        self.plugins.playtest = Some((args, completion));
        self.start_play(mode);
        if !self.game.is_playing() {
            if let Some((_, completion)) = self.plugins.playtest.take() {
                let _ = completion.set(Err("Could not start the playtest".into()));
            }
        }
    }

    fn finish_stopped_plugin_playtest(&mut self) {
        if !self.game.is_playing() {
            if let Some((_, completion)) = self.plugins.playtest.take() {
                let _ = completion.set(Ok("null".into()));
            }
        }
    }

    pub fn stop_play(&mut self) {
        self.with_game_host(|game, host| game.stop_play(host));
        self.flush_pending_asset_retries_for_play();
        self.weld_place = None;
        self.release_anim_editor_for_play();
        self.plugins.stop_edit_audio_vm_state();
        self.plugins.reset_edit_timer_walls();
        self.finish_stopped_plugin_playtest();
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            self.game.textures.evict_all_loose();
            self.game.assets.trim_memory();
        }
        self.restore_place_context();
    }

    /// After a teleported session: asset delivery answers for the open place again.
    fn restore_place_context(&self) {
        if let Some(place) = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|o| o.place_id)
            .or_else(|| self.live_team_create_place())
        {
            rustudio_account::session::set_place_context(place);
        }
    }

    /// A play-testing teleport whose destination is ready: this session
    /// ends and Play starts on the destination (rustudio-player play_teleport.rs).
    fn teleport_tick(&mut self) {
        if !self.game.poll_teleport() {
            return;
        }
        let Some(mode) = self.game.play.as_ref().map(|p| p.mode) else { return };
        self.with_game_host(|game, host| game.stop_play(host));
        self.start_play(mode);
    }

    pub fn show_play_side(&mut self, side: Side) {
        self.with_game_host(|game, host| game.show_play_side(side, host));
    }

    pub fn show_play_client(&mut self, client_idx: usize) {
        self.with_game_host(|game, host| game.show_play_client(client_idx, host));
    }

    pub fn play_tick(&mut self, ctx: &egui::Context, dt: f32) {
        let (no_ui, shift) = (self.harness.run.no_ui, self.harness.run.input.shift);
        self.game.keep_game_settings = self.harness.keeps_game_settings();
        self.with_game_host(|game, host| game.play_tick(ctx, dt, host, no_ui, shift));
        self.finish_close();
        self.teleport_tick();
        self.finish_stopped_plugin_playtest();
    }

    /// play_tick for a window the compositor isn't drawing (app.rs background_tick).
    pub fn play_tick_hidden(&mut self, dt: f32) {
        let no_ui = self.harness.run.no_ui;
        self.game.keep_game_settings = self.harness.keeps_game_settings();
        self.with_game_host(|game, host| game.play_tick_hidden(dt, host, no_ui));
        self.finish_close();
        self.teleport_tick();
        self.finish_stopped_plugin_playtest();
    }

    /// Stop as the Stop button / Shift+F5 / MCP `stop`: the first one closes
    /// the session as Studio does (the clients leave, BindToClose callbacks
    /// run up to the shutdown deadline); one while that runs ends it now.
    /// (`stop_play` stays the immediate stop for everything else.)
    pub fn request_stop(&mut self) {
        if !self.game.is_playing() {
            return;
        }
        self.with_game_host(|game, host| game.request_stop(host));
        if !self.game.is_playing() {
            self.stop_play();
        } else {
            self.finish_close();
        }
    }

    /// A close that finished ends the session.
    fn finish_close(&mut self) {
        if self.game.close_finished() {
            self.stop_play();
        }
    }
}
