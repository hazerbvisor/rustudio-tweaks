//! A Play worker owns its Game and both Lua VMs for their entire lifetime.
//! Messages contain input and published frame data; Lua handles never cross
//! the boundary.

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use crate::game::Game;

type Job = Box<dyn FnOnce(&mut Game, &mut WorkerHost) + Send>;

pub(crate) struct PlayWorker {
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

impl PlayWorker {
    fn spawn(
        hooks: Box<dyn GameHost + Send>,
        init: impl FnOnce(&mut Game, &mut WorkerHost) + Send + 'static,
    ) -> io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let thread = thread::Builder::new()
            .name("rustudio-gameplay".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
            let mut game = Game::new(None);
            let mut host = WorkerHost { hooks, end_test: None };
            init(&mut game, &mut host);
            loop {
                // While the world's physics batch runs, look in on it between
                // jobs: its tick's server half can run before the next step
                // arrives (Game::play_worker_idle).
                let job = if game.play_worker_idle_due() {
                    match queue.recv_timeout(std::time::Duration::from_micros(250)) {
                        Ok(job) => job,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            game.play_worker_idle();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match queue.recv() {
                        Ok(job) => job,
                        Err(_) => break,
                    }
                };
                job(&mut game, &mut host);
            }
            game.stop_play(&mut host);
        })?;
        Ok(Self { jobs: Some(jobs), thread: Some(thread) })
    }

    /// Frame steps have one outstanding publication. UI commands share
    /// the same ordered queue and can arrive while that frame renders.
    fn submit<R: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Game, &mut WorkerHost) -> R + Send + 'static,
    ) -> Result<Receiver<R>, mpsc::RecvError> {
        let (done, reply) = mpsc::sync_channel(1);
        self.post(move |game, host| {
            let _ = done.send(run(game, host));
        })?;
        Ok(reply)
    }

    fn post(&self, run: impl FnOnce(&mut Game, &mut WorkerHost) + Send + 'static) -> Result<(), mpsc::RecvError> {
        self.jobs.as_ref().expect("live Play worker").send(Box::new(run)).map_err(|_| mpsc::RecvError)
    }
}

impl Drop for PlayWorker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review Focus 3: the fixed simulation's clock and callbacks live in the
    /// Game the worker owns, so a threaded Play runs 60 simulation frames a
    /// simulated second like the direct one.
    #[test]
    fn fixed_sim_runs_on_the_play_worker() {
        let mut game = Game::new(None);
        rustudio_core::authority::set_server(&mut game.doc);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let bind = r#"
            _G.n = 0
            game:GetService("RunService"):BindToSimulation(function() _G.n += 1 end, Enum.StepFrequency.Hz60)
        "#;
        assert_eq!(game.run_luau_as(Side::Server, bind, rustudio_engine::runtime::security::GAME), None);
        for _ in 0..60 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let e = game.run_luau(Side::Server, "error('N[' .. tostring(_G.n) .. ']', 0)").unwrap_or_default();
        let n: i32 = e.split("N[").nth(1).and_then(|r| r.split(']').next()).and_then(|v| v.parse().ok()).unwrap_or(-1);
        assert!((59..=61).contains(&n), "{e}");
    }

    #[test]
    fn gameplay_commands_execute_in_order_on_one_thread() {
        let worker = PlayWorker::spawn(Box::new(()), |game, _| { game.frame_no = 12; }).unwrap();
        let update = |game: &mut Game, _: &mut WorkerHost| {
            game.frame_no += 1;
            (thread::current().id(), game.frame_no)
        };
        let first = worker.submit(update).unwrap().recv().unwrap();
        let second = worker.submit(update).unwrap().recv().unwrap();
        assert_ne!(first.0, thread::current().id());
        assert_eq!(first.0, second.0);
        assert_eq!((first.1, second.1), (13, 14));
    }

    /// A `--fixed-dt` replay with the worker (RUSTUDIO_PLAY_WORKER=1) steps
    /// the same simulation as the direct path: every display joins its
    /// step, the worker knows the fixed step, and no step is skipped.
    #[test]
    fn fixed_step_worker_publishes_every_step() {
        let mut game = Game::new(None);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        let ctx = egui::Context::default();
        let start = game.play.as_ref().unwrap().time;
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let worker = &game.play_thread.as_ref().unwrap().worker;
        assert_eq!(worker.submit(|game, _| game.fixed_dt).unwrap().recv().unwrap(), Some(1.0 / 60.0));
        // (the view shows the state published before the last step)
        let shown = game.play.as_ref().unwrap().time - start;
        assert!((shown - 29.0 / 60.0).abs() < 1e-4, "{shown}");
        game.stop_play(&mut ());
    }

    /// A gameplay step longer than a display frame (a server script busy for
    /// 8 ms each Heartbeat, past a 144 Hz refresh) is waited for: every
    /// display shows a new state, none the last one again.
    #[test]
    fn display_waits_for_a_step_longer_than_its_frame() {
        let mut game = Game::new(None);
        let sss = game.doc.find_child(game.doc.dom.root_ref(), "ServerScriptService").unwrap();
        game.doc.dom.insert(
            sss,
            rbx_dom_weak::InstanceBuilder::new("Script").with_name("Slow").with_property(
                "Source",
                r#"game:GetService("RunService").Heartbeat:Connect(function()
                    local t = os.clock()
                    while os.clock() - t < 0.008 do end
                end)"#
                    .to_string(),
            ),
        );
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            game.play_tick(&ctx, 1.0 / 144.0, &mut (), true, false);
        }
        let mut shown = game.play.as_ref().unwrap().time;
        for frame in 0..12 {
            game.play_tick(&ctx, 1.0 / 144.0, &mut (), true, false);
            let now = game.play.as_ref().unwrap().time;
            assert!(now > shown, "display {frame} showed the last state again ({now} after {shown})");
            shown = now;
        }
        game.stop_play(&mut ());
    }

    #[test]
    fn datamodel_shutdown_returns_to_the_edit_document() {
        use rustudio_engine::runtime::security;
        let mut game = Game::new(None);
        let original = game.doc.dom.root_ref();
        let mut host = ();
        game.start_play(RunMode::Run, &mut host, false, None);
        game.with_side(Side::Server, |rt, _, _| {
            security::with_main_identity(&rt.lua, security::CORE, || rt.lua.load(r#"
                local part = Instance.new("Part", workspace)
                part.Name = "PlayOnly"
                game:Shutdown()
            "#).exec())
        }).unwrap().unwrap();
        let ctx = egui::Context::default();
        game.play_tick(&ctx, 1.0 / 60.0, &mut host, true, false);
        assert!(!game.is_playing());
        assert_eq!(game.doc.dom.root_ref(), original);
        assert!(game.doc.find_named(game.doc.workspace().unwrap(), "PlayOnly").is_none());
    }

    #[test]
    fn worker_mutates_the_live_world_and_publishes_to_the_view_in_order() {
        let mut game = Game::new(None);
        game.start_play_threaded(RunMode::Run, &mut (), false, Some((731, 419)));
        assert!(game.is_playing());
        assert!(game.run_luau(Side::Server, "assert(game.GameId == 731 and game.PlaceId == 419)").is_none());
        let original = game.doc.dom.root_ref();
        assert!(game.run_luau(Side::Server, r#"
            local value = Instance.new("IntValue", workspace)
            value.Name = "PublicationTest"
            value.Value = 17
        "#).is_none());
        let find = |doc: &Document| {
            let ws = doc.workspace().unwrap();
            doc.dom.get_by_ref(ws).unwrap().children().iter().find_map(|r| {
                let i = doc.dom.get_by_ref(*r)?;
                (i.name == "PublicationTest").then(|| doc.prop(*r, "Value")).flatten()
            })
        };
        assert!(find(&game.doc).is_none());
        let ctx = egui::Context::default();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert!(find(&game.doc).is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert_eq!(find(&game.doc), Some(rbx_dom_weak::types::Variant::Int64(17)));
        assert_eq!(game.doc.dom.root_ref(), original);

        let ws = game.doc.workspace().unwrap();
        let r = game.doc.insert(ws, InstanceBuilder::new("IntValue").with_name("EditorValue"));
        game.doc.rename(r, "RenamedValue");
        game.doc.set_props("Set Value", vec![(r, rbx_dom_weak::ustr("Value"), Variant::Int64(42))], None);
        game.doc.selection = vec![r];
        assert!(game.run_luau(Side::Server, "assert(workspace.RenamedValue.Value == 42)").is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        assert_eq!(game.doc.selection, vec![r]);
        assert_eq!(game.doc.remove(&[r]), 1);
        assert!(game.run_luau(Side::Server, "assert(workspace:FindFirstChild('RenamedValue') == nil)").is_none());
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
        game.doc.undo();
        assert!(game.run_luau(Side::Server, "assert(workspace.RenamedValue.Value == 42)").is_none());

        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert!(find(&game.doc).is_none());
        game.start_play_threaded(RunMode::Run, &mut (), false, None);
        assert!(find(&game.doc).is_none());
        game.stop_play(&mut ());
    }

    /// With the Play worker on, the main thread has no client VM of its own:
    /// the in-game menu's Settings page reads UserGameSettings published in
    /// PlayView.settings so toggling CameraYInverted On then Off (even after
    /// the 1 s `shown` window expires), changing MouseSensitivity, and
    /// changing MasterVolume all round-trip cleanly.
    /// A threaded Play on a phone: the client's scripts, starting when the
    /// player joins (mech::PLAY_JOIN_DELAY_S), see the phone, not a desktop.
    #[test]
    fn threaded_play_starts_with_the_simulated_flags() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let rf = game.doc.find_child(root, "ReplicatedFirst")
            .unwrap_or_else(|| game.doc.dom.insert(root, rbx_dom_weak::InstanceBuilder::new("ReplicatedFirst").with_name("ReplicatedFirst")));
        game.doc.dom.insert(rf, rbx_dom_weak::InstanceBuilder::new("LocalScript").with_property("Source", r#"
            _G.pref = game:GetService("UserInputService").PreferredInput.Name
        "#.to_string()));
        let panel = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1914.0, 718.0));
        let view = crate::device_view::DeviceView::layout(panel, rustudio_core::devices::preset("iphone_14").unwrap(),
            rustudio_core::devices::Orientation::Landscape, crate::device_view::Scaling::FitToWindow,
            rustudio_core::devices::Insets::default(), 96.0, 1.0);
        game.viewport_rect = view.screen_win;
        game.device = Some(view);
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        let ctx = egui::Context::default();
        for _ in 0..10 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        let e = game.run_luau(Side::Client, "error('PREF[' .. tostring(_G.pref) .. ']', 0)").unwrap_or_default();
        assert!(e.contains("PREF[Touch]"), "{e}");
    }

    #[test]
    fn game_menu_settings_round_trip_with_play_worker() {
        use crate::play::game::game_menu::MenuPage;

        let mut game = Game::new(None);
        game.keep_game_settings = false;
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        assert!(game.has_play_worker());
        assert!(game.play_side_lua(Side::Client).is_none(), "client VM lives on the worker");

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        if let Some(prop) = fonts.families.get(&egui::FontFamily::Proportional).cloned() {
            for fam in ["medium", "bold", "tabler", "tabler-filled", "mono-bold"] {
                fonts.families.insert(egui::FontFamily::Name(fam.into()), prop.clone());
            }
        }
        ctx.set_fonts(fonts);
        let rect = Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        let mut time = 10.0f64;

        let step_worker = |game: &mut Game, ctx: &egui::Context| {
            for _ in 0..3 {
                game.play_tick(ctx, 1.0 / 60.0, &mut (), false, false);
                game.play_thread.as_ref().unwrap().worker.submit(|_, _| ()).unwrap().recv().unwrap();
            }
        };

        let draw_menu = |game: &mut Game, ctx: &egui::Context, t: f64, click: Option<egui::Pos2>| {
            let mut run_frame = |events: Vec<egui::Event>, ft: f64| {
                let raw = egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(ft),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    game.game_menu(ui, rect);
                });
                out.textures_delta.clear();
            };
            if let Some(pos) = click {
                run_frame(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: true,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    t,
                );
                run_frame(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    t + 0.02,
                );
            } else {
                run_frame(Vec::new(), t);
            }
        };

        let read_client_ugs = |game: &Game| {
            game.play_thread
                .as_ref()
                .unwrap()
                .worker
                .submit(|g, _| {
                    g.with_play_side(Side::Client, |rt, _, _| {
                        crate::play::game::game_menu::user_game_settings(&rt.lua)
                    })
                    .flatten()
                })
                .unwrap()
                .recv()
                .unwrap()
                .expect("client UserGameSettings")
        };

        step_worker(&mut game, &ctx);
        let initial = game
            .play
            .as_ref()
            .and_then(|s| s.presentation.as_ref())
            .and_then(|v| v.settings)
            .expect("PlayView publishes initial UserGameSettings");
        assert!(!initial.inverted);

        // Open the menu directly onto the Settings page with the open tween
        // complete so the controls are on-screen and interactive.
        game.toggle_game_menu();
        {
            let m = &mut game.play.as_mut().unwrap().game.menu;
            m.page = MenuPage::Settings;
            m.changed_at = None;
        }
        draw_menu(&mut game, &ctx, time, None);

        let view = game.play.as_ref().unwrap().game.menu.rects["page"];
        let w = view.width();
        let top = view.min + egui::vec2(0.0, 5.0);
        let sens_more = egui::pos2(view.max.x - 96.0, top.y + 25.0);
        let vol_less = egui::pos2(view.max.x - 0.6 * w + 16.0, top.y + 75.0);
        let inv_arrow = egui::pos2(view.max.x - 16.0, top.y + 125.0);

        // 1. Toggle CameraYInverted Off -> On.
        time += 0.1;
        draw_menu(&mut game, &ctx, time, Some(inv_arrow));
        step_worker(&mut game, &ctx);
        let after_on = read_client_ugs(&game);
        assert!(after_on.inverted, "CameraYInverted should become true: {after_on:?}");
        let published_on = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!(published_on.inverted, "PlayView.settings should publish inverted=true: {published_on:?}");

        // 2. Advance past the 1 s `shown` hold so the menu must read
        // PlayView.settings, then toggle CameraYInverted On -> Off.
        time += 2.0;
        draw_menu(&mut game, &ctx, time, None);
        time += 0.1;
        draw_menu(&mut game, &ctx, time, Some(inv_arrow));
        step_worker(&mut game, &ctx);
        let after_off = read_client_ugs(&game);
        assert!(!after_off.inverted, "CameraYInverted should toggle back to false: {after_off:?}");
        let published_off = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!(!published_off.inverted, "PlayView.settings should publish inverted=false: {published_off:?}");

        // 3. Increment Camera Sensitivity and decrement Volume, then verify
        // both update on the client VM and publish back in PlayView.settings.
        time += 2.0;
        draw_menu(&mut game, &ctx, time, Some(sens_more));
        step_worker(&mut game, &ctx);
        let after_sens = read_client_ugs(&game);
        assert!(
            after_sens.sensitivity > initial.sensitivity + 0.01,
            "MouseSensitivity should increase: {} -> {}",
            initial.sensitivity,
            after_sens.sensitivity
        );
        let published_sens = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!((published_sens.sensitivity - after_sens.sensitivity).abs() < 1e-4);

        time += 2.0;
        draw_menu(&mut game, &ctx, time, Some(vol_less));
        step_worker(&mut game, &ctx);
        let after_vol = read_client_ugs(&game);
        assert!(
            after_vol.volume < initial.volume - 0.05,
            "MasterVolume should decrease: {} -> {}",
            initial.volume,
            after_vol.volume
        );
        let published_vol = game.play.as_ref().unwrap().presentation.as_ref().unwrap().settings.unwrap();
        assert!((published_vol.volume - after_vol.volume).abs() < 1e-4);

        game.stop_play(&mut ());
    }

    #[test]
    fn async_play_start_finishes_via_poll_without_blocking() {
        let mut game = Game::new(None);
        game.start_play_threaded_async(RunMode::Run, &mut (), false, None);
        assert!(game.is_play_starting());
        assert!(!game.is_playing());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while game.poll_play_start(&mut ()) {
            assert!(std::time::Instant::now() < deadline, "async play startup timed out");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!game.is_play_starting());
        assert!(game.is_playing());
        assert!(game.has_play_worker());
        // Worker's throwaway saved_doc DOM was discarded to avoid holding a duplicate copy.
        let worker_saved_len = game.on_play_worker(|g| g.play_saved_doc().map_or(0, |d| d.dom.len())).unwrap();
        assert!(worker_saved_len <= 1, "worker saved_doc should be a placeholder, got {worker_saved_len}");
        game.stop_play(&mut ());
        assert!(!game.is_playing());
    }

    #[test]
    fn async_play_start_can_be_cancelled_mid_boot() {
        let mut game = Game::new(None);
        game.start_play_threaded_async(RunMode::Run, &mut (), false, None);
        assert!(game.is_play_starting());
        game.cancel_play_start();
        assert!(!game.is_play_starting());
        assert!(!game.is_playing());
    }

    /// ThreadedPlay mirrors the client document into a new `Document` with a
    /// distinct `doc.id`. StyleSheet properties written on the worker thread
    /// must still be visible when `Gui::draw` lays out the mirrored `game.doc`
    /// on the main thread (CoreGui Escape Menu, Chat, PlayerList).
    #[test]
    fn styled_properties_render_on_mirrored_play_document() {
        use rbx_dom_weak::types::{UDim, UDim2};
        let mut game = Game::new(None);
        let sg_parent = game.doc.find_child(game.doc.dom.root_ref(), "StarterGui").unwrap();
        let sg = game.doc.dom.insert(sg_parent, InstanceBuilder::new("ScreenGui").with_name("StyledTestGui"));
        let sheet = game.doc.dom.insert(sg, InstanceBuilder::new("StyleSheet").with_name("Sheet"));
        let _rule = game.doc.dom.insert(
            sheet,
            InstanceBuilder::new("StyleRule").with_name("Rule").with_property("Selector", ".StyledBtn"),
        );
        let _link = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("StyleLink").with_property("StyleSheet", sheet),
        );
        let _frame = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("Frame")
                .with_name("Btn")
                .with_property("Size", UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
        );
        let _script = game.doc.dom.insert(
            sg,
            InstanceBuilder::new("LocalScript").with_name("Apply").with_property(
                "Source",
                r#"
local sg = script.Parent
sg:WaitForChild("Sheet"):WaitForChild("Rule"):SetProperties({ Size = UDim2.fromOffset(180, 44) })
sg:WaitForChild("Btn"):AddTag("StyledBtn")
"#,
            ),
        );
        game.fixed_dt = Some(1.0 / 60.0);
        game.start_play_threaded(RunMode::Play, &mut (), false, None);
        let mut found = None;
        let ctx = egui::Context::default();
        let mut gui = rustudio_engine::gui::Gui::default();
        let mut store = rustudio_core::assets::AssetStore::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        for _ in 0..40 {
            game.threaded_step(PlayKeyboard::unfocused(), 1.0 / 60.0, &mut ());
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui.painter();
                gui.draw(
                    ui.ctx(),
                    painter,
                    rustudio_engine::gui::DrawIn {
                        render_state: None,
                        doc: &game.doc,
                        cam: &game.cam,
                        rect,
                        store: &mut store,
                        doc_dir: None,
                        playing: true,
                        fixed_step: true,
                        roots: rustudio_engine::gui::Roots::View,
                    },
                );
            });
            out.textures_delta.clear();
            for inst in game.doc.dom.descendants_of(game.doc.dom.root_ref()) {
                if inst.name == "Btn" && inst.class == "Frame" {
                    if let Some(b) = gui.layout.get(&inst.referent()) {
                        if (b.size[0] - 180.0).abs() < 1.0 && (b.size[1] - 44.0).abs() < 1.0 {
                            found = Some(b.size);
                            break;
                        }
                    }
                }
            }
            if found.is_some() {
                break;
            }
        }
        let diag = {
            let sh = rustudio_engine::gui::share();
            let btns: Vec<_> = game
                .doc
                .dom
                .descendants_of(game.doc.dom.root_ref())
                .into_iter()
                .filter(|i| i.name == "Btn" && i.class == "Frame")
                .map(|i| (i.referent(), gui.layout.get(&i.referent()).map(|b| b.size)))
                .collect();
            format!(
                "mirror_doc_id={} aliases={:?} styled_docs={:?} btns={:?} log={:?}",
                game.doc.id,
                sh.styled_doc_alias,
                sh.styled_by_doc.iter().map(|(&k, v)| (k, v.len())).collect::<Vec<_>>(),
                btns,
                game.log.iter().map(|l| &l.text).collect::<Vec<_>>(),
            )
        };
        game.stop_play(&mut ());
        assert!(
            found.is_some(),
            "ThreadedPlay mirror must inherit StyleSheet properties from the live client doc ({diag})"
        );
    }
}
use egui::Rect;
use rbx_dom_weak::{Instance, InstanceBuilder, Ustr, types::{Ref, Variant}};
use rustudio_core::{doc::{Document, Mark, Marks, Reader}, log::LogLine};
use rustudio_engine::{
    gui::{GuiBox, GuiEvent},
    runtime::{RunMode, Side},
};
use rustudio_render::{
    camera::Camera,
    snapshot::{RenderSnapshot, SnapshotReceiver, SnapshotSource},
};

use crate::{
    game::GameHost,
    keys::PhysicalKeys,
    play::{PlayKeyboard, PlaySession, game::{Flash, PlayInput}},
};

/// Information needed by the Play chrome and the game viewport. The
/// presentation copy contains no Runtime, simulated bodies, or Lua values.
pub(super) struct PlayView {
    pub(crate) has_character: bool,
    pub(crate) skip: rustc_hash::FxHashSet<Ref>,
    pub(crate) chat_on: bool,
    pub(crate) topbar_inset: Option<rustudio_engine::ltypes::LRect>,
    pub(crate) backpack_on: bool,
    pub(crate) emotes_on: bool,
    pub(crate) hotbar: Vec<(String, String, bool)>,
    status: String,
    /// The client's UserGameSettings (the in-game menu's Settings page
    /// shows them; the main thread has no client to ask).
    pub(crate) settings: Option<crate::play::game::game_menu::MenuSettings>,
}

struct ClientWindowFrame {
    client_id: u64,
    name: String,
    snapshot: Option<RenderSnapshot>,
    mouse_behavior: u32,
    mouse_icon: bool,
    cursor_image: Option<String>,
    clickable: bool,
    kicked: Option<String>,
    core_scripts_active: bool,
    chat_on: bool,
    topbar_inset: Option<rustudio_engine::ltypes::LRect>,
    flashes: Vec<Flash>,
    has_character: bool,
}

#[derive(Default)]
struct SnapshotSources {
    main: SnapshotSource,
    /// Keyed by stable monotonic `client_id` so disconnecting one client never
    /// shifts another surviving client's delta snapshot base.
    clients: rustc_hash::FxHashMap<u64, SnapshotSource>,
    /// Previous `(Side, viewed_client)` captured on `main`, so `Replace`
    /// snapshots attach the exact `old_ref -> new_ref` rekey map.
    last_main: Option<(Side, usize)>,
}

struct Presentation {
    snapshot: RenderSnapshot,
    view: PlayView,
    time: f64,
    showing: Side,
    client_count: usize,
    viewed_client: usize,
    multi_client: bool,
    multi_window: bool,
    focused_client: Option<usize>,
    client_ids: Vec<u64>,
    client_names: Vec<String>,
    client_frames: Vec<ClientWindowFrame>,
    mouse_behavior: u32,
    mouse_icon: bool,
    camera_scriptable: bool,
    cursor_image: Option<String>,
    clickable: bool,
    kicked: Option<String>,
    /// The session's close (Stop) finished.
    close_done: bool,
    flashes: Vec<Flash>,
    /// Roblox's CoreScripts started on the worker's client (Escape and the
    /// Play chrome then belong to them, not rustudio's own menu).
    core_scripts_active: bool,
}

enum PublishedFrame {
    Updated(Presentation),
    Reuse,
    Stopped,
}

struct Publication {
    frame: PublishedFrame,
    log: Vec<LogLine>,
    end_test: Option<String>,
    scopes: Vec<(&'static str, f64, u64)>,
    follow_local_input: bool,
    publish_ui: Option<Box<dyn FnOnce() + Send>>,
    /// The coarse terrain levels' chunks the step changed, meshed on the
    /// worker (`Game::terrain_lod`).
    terrain_lod: Vec<rustudio_core::terrain::LodMesh>,
}

pub(crate) struct ThreadedPlay {
    worker: PlayWorker,
    pending: Option<Receiver<(Publication, SnapshotSources)>>,
    source: Option<SnapshotSources>,
    receiver: SnapshotReceiver,
    follow_local_input: bool,
    worker_overrunning: bool,
    deferred_dt: f32,
    queued_edits: Option<EditorEdits>,
}

/// Non-blocking two-phase Play startup state machine so `android_main` (and
/// desktop UI) never stalls on avatar HTTP checks, `DataModelPatch.rbxm`,
/// DataModel replication, Physics init, or Luau compilation.
pub(crate) struct PendingPlayStart(PendingPlayStartInner);

enum PendingPlayStartInner {
    WaitAccount {
        mode: RunMode,
        multi_clients: Option<usize>,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        started: rustudio_core::time::Instant,
        max: std::time::Duration,
        default_hq: bool,
    },
    WaitWorker {
        mode: RunMode,
        clear: bool,
        default_hq: bool,
        worker: PlayWorker,
        startup_rx: Receiver<(Publication, SnapshotSources)>,
    },
}

struct WorkerHost {
    hooks: Box<dyn GameHost + Send>,
    end_test: Option<String>,
}

impl GameHost for WorkerHost {
    fn load_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
        self.hooks.load_plugins(runtime);
    }

    fn unload_plugins(&mut self, runtime: &rustudio_engine::runtime::Runtime) {
        self.hooks.unload_plugins(runtime);
    }

    fn plugin_pins(&self, lua: &mlua::Lua) -> std::collections::HashSet<Ref> {
        self.hooks.plugin_pins(lua)
    }

    fn keep_play_layout(&self, old: &std::collections::HashMap<Ref, GuiBox>, new: &mut std::collections::HashMap<Ref, GuiBox>) {
        self.hooks.keep_play_layout(old, new);
    }

    fn end_test(&mut self, value: String, _: &[LogLine]) {
        self.end_test = Some(value);
    }
}

struct Input {
    keyboard: PlayKeyboard,
    phys: PhysicalKeys,
    viewport: Rect,
    native_safe_insets: [f32; 4],
    device: Option<crate::device_view::DeviceView>,
    input_flip: crate::game::InputFlip,
    controller_on: bool,
    editor_camera: Option<Camera>,
    frame_no: u64,
    profile_lua: bool,
    events: PlayInput,
    gui_events: Vec<GuiEvent>,
    gui_layout: Option<std::collections::HashMap<Ref, GuiBox>>,
    mouse_delta: glam::Vec2,
    mouse_moved: bool,
    mouse_move_processed: bool,
    mouse_buttons: Vec<(u8, bool, bool)>,
    touch_input: Vec<(crate::touch::TouchEvent, bool)>,
    wheel: Vec<f32>,
    wheel_processed: bool,
    menu_open: bool,
    menu_events: Vec<bool>,
    settings: Vec<String>,
    reset: bool,
    leave: bool,
    key_taps: Vec<(egui::Key, bool)>,
    active: bool,
    edits: EditorEdits,
    /// Multi-window mode: which Client OS window currently has focus (`None`
    /// when the Server window is focused).
    multi_window_focused: Option<Option<usize>>,
    /// Per-client GUI layout boxes and viewport rects from all open Client OS
    /// windows so every client keeps accurate AbsoluteSize/AbsolutePosition.
    client_gui_layouts: Vec<(usize, std::collections::HashMap<Ref, GuiBox>)>,
    client_viewports: Vec<(usize, Rect)>,
    /// Per-client Full Quality (HQ) overrides keyed by `client_id`.
    client_full_quality: Vec<(u64, bool)>,
}

impl Input {
    fn take(game: &mut Game, keyboard: PlayKeyboard, edits: EditorEdits) -> Self {
        let s = game.play.as_mut().expect("Play presentation session");
        if s.multi_window {
            let focused = s.focused_client;
            let mut client_gui_layouts = Vec::new();
            let mut client_viewports = Vec::new();
            let mut client_full_quality = Vec::with_capacity(s.client_windows.len());
            for (idx, win) in s.client_windows.iter_mut().enumerate() {
                client_full_quality.push((win.client_id, win.full_quality));
                if win.viewport_rect != Rect::NOTHING {
                    client_viewports.push((idx, win.viewport_rect));
                }
                if std::mem::take(&mut win.pending_gui_layout_changed) {
                    client_gui_layouts.push((idx, std::mem::take(&mut win.pending_gui_layout)));
                }
                if focused != Some(idx) {
                    win.pending_keyboard = None;
                    win.pending_input = PlayInput::default();
                    win.pending_gui_events.clear();
                    win.pending_mouse_delta = glam::Vec2::ZERO;
                    win.pending_mouse_moved = false;
                    win.pending_mouse_move_processed = false;
                    win.pending_uis_mouse.clear();
                    win.pending_wheel.clear();
                    win.pending_wheel_processed = false;
                    win.pending_key_taps.clear();
                    win.pending_active = false;
                }
            }
            let (
                keyboard,
                phys,
                viewport,
                events,
                gui_events,
                mouse_delta,
                mouse_moved,
                mouse_move_processed,
                mouse_buttons,
                wheel,
                wheel_processed,
                key_taps,
                active,
            ) = if let Some(idx) = focused.filter(|&i| i < s.client_windows.len()) {
                let win = &mut s.client_windows[idx];
                let kb = win.pending_keyboard.take().unwrap_or_else(PlayKeyboard::unfocused);
                let vp = if win.viewport_rect != Rect::NOTHING {
                    win.viewport_rect
                } else {
                    game.viewport_rect
                };
                (
                    kb,
                    win.phys.clone(),
                    vp,
                    std::mem::take(&mut win.pending_input),
                    std::mem::take(&mut win.pending_gui_events),
                    std::mem::take(&mut win.pending_mouse_delta),
                    std::mem::take(&mut win.pending_mouse_moved),
                    std::mem::take(&mut win.pending_mouse_move_processed),
                    std::mem::take(&mut win.pending_uis_mouse),
                    std::mem::take(&mut win.pending_wheel),
                    std::mem::take(&mut win.pending_wheel_processed),
                    std::mem::take(&mut win.pending_key_taps),
                    std::mem::take(&mut win.pending_active),
                )
            } else {
                (
                    PlayKeyboard::unfocused(),
                    PhysicalKeys::default(),
                    game.viewport_rect,
                    PlayInput::default(),
                    Vec::new(),
                    glam::Vec2::ZERO,
                    false,
                    false,
                    Vec::new(),
                    Vec::new(),
                    false,
                    Vec::new(),
                    false,
                )
            };
            let p = &mut s.game;
            return Self {
                keyboard,
                phys,
                viewport,
                native_safe_insets: game.native_safe_insets,
                device: game.device.clone(),
                input_flip: game.input_flip,
                controller_on: game.controller_on,
                editor_camera: (s.showing == Side::Server).then(|| game.cam.clone()),
                frame_no: game.frame_no,
                profile_lua: rustudio_core::bench::lua_prof_on(),
                events,
                gui_events,
                gui_layout: None,
                mouse_delta,
                mouse_moved,
                mouse_move_processed,
                mouse_buttons,
                touch_input: Vec::new(),
                wheel,
                wheel_processed,
                menu_open: p.menu_open,
                menu_events: std::mem::take(&mut p.menu_events),
                settings: std::mem::take(&mut p.menu.lua),
                reset: std::mem::take(&mut p.reset_request),
                leave: std::mem::take(&mut p.leave_request),
                key_taps,
                active,
                edits,
                multi_window_focused: Some(focused),
                client_gui_layouts,
                client_viewports,
                client_full_quality,
            };
        }
        let p = &mut s.game;
        let gui_layout = std::mem::take(&mut p.gui_layout_changed)
            .then(|| std::mem::take(&mut p.gui_layout));
        Self {
            keyboard,
            phys: game.phys.clone(),
            viewport: game.viewport_rect,
            native_safe_insets: game.native_safe_insets,
            device: game.device.clone(),
            input_flip: game.input_flip,
            controller_on: game.controller_on,
            editor_camera: (s.showing == Side::Server).then(|| game.cam.clone()),
            frame_no: game.frame_no,
            profile_lua: rustudio_core::bench::lua_prof_on(),
            events: std::mem::take(&mut p.input),
            gui_events: std::mem::take(&mut p.gui_events),
            gui_layout,
            mouse_delta: std::mem::take(&mut s.mouse_delta),
            mouse_moved: std::mem::take(&mut s.mouse_moved),
            mouse_move_processed: std::mem::take(&mut s.mouse_move_processed),
            mouse_buttons: std::mem::take(&mut p.uis_mouse),
            touch_input: std::mem::take(&mut p.touch_input),
            wheel: std::mem::take(&mut s.wheel),
            wheel_processed: std::mem::take(&mut s.wheel_processed),
            menu_open: p.menu_open,
            menu_events: std::mem::take(&mut p.menu_events),
            settings: std::mem::take(&mut p.menu.lua),
            reset: std::mem::take(&mut p.reset_request),
            leave: std::mem::take(&mut p.leave_request),
            key_taps: std::mem::take(&mut p.key_taps),
            active: std::mem::take(&mut p.input_active),
            edits,
            multi_window_focused: None,
            client_gui_layouts: Vec::new(),
            client_viewports: Vec::new(),
            client_full_quality: Vec::new(),
        }
    }

    fn apply(self, game: &mut Game) -> PlayKeyboard {
        rustudio_core::bench::set_lua_profiling(self.profile_lua);
        self.edits.apply(game);
        if let Some(focused) = self.multi_window_focused {
            game.set_focused_client(focused);
        }
        game.phys = self.phys;
        game.viewport_rect = self.viewport;
        game.native_safe_insets = self.native_safe_insets;
        game.device = self.device;
        game.input_flip = self.input_flip;
        game.controller_on = self.controller_on;
        if let Some(camera) = self.editor_camera {
            game.cam = camera;
        }
        game.frame_no = self.frame_no;
        if !self.client_gui_layouts.is_empty()
            || !self.client_viewports.is_empty()
            || !self.client_full_quality.is_empty()
        {
            game.server_front();
            let prev = game.play.as_ref().map_or(0, |s| s.active_client);
            for (cid, hq) in self.client_full_quality {
                let idx = game
                    .play
                    .as_ref()
                    .and_then(|s| s.client_ids.iter().position(|&id| id == cid));
                if let Some(idx) = idx {
                    game.swap_client(idx);
                    if let Some(s) = game.play.as_mut() {
                        s.full_quality = hq;
                    }
                }
            }
            for (idx, layout) in self.client_gui_layouts {
                game.swap_client(idx);
                if let Some(s) = game.play.as_mut() {
                    s.game.gui_layout = layout;
                }
            }
            for (idx, rect) in self.client_viewports {
                game.swap_client(idx);
                if let Some(s) = game.play.as_mut() {
                    if let Some(w) = s.client.as_mut().and_then(|c| c.world.as_mut()) {
                        w.input.view_size = [rect.width(), rect.height()];
                    }
                }
            }
            game.swap_client(prev);
            game.shown_front();
        }
        let multi_window = self.multi_window_focused.is_some();
        let target_idx = self.multi_window_focused.flatten();
        if multi_window {
            let Some(idx) = target_idx else {
                return self.keyboard;
            };
            game.server_front();
            let prev = game.play.as_ref().map_or(0, |s| s.active_client);
            game.swap_client(idx);
            let pointer = self.events.pointer.map(|pointer| game.resolve_play_pointer(pointer));
            let ray_clicks = self.events.ray_clicks.into_iter()
                .filter_map(|(pointer, button)| game.resolve_play_pointer(pointer).click.map(|(r, at)| (r, at, button)))
                .collect::<Vec<_>>();
            if let Some(s) = game.play.as_mut() {
                let p = &mut s.game;
                p.input.pointer = pointer;
                p.input.clicks.extend(self.events.clicks);
                p.input.clicks.extend(ray_clicks);
                p.input.buttons.extend(self.events.buttons);
                p.input.chat.extend(self.events.chat);
                p.input.slots.extend(self.events.slots);
                p.input.slot_moves.extend(self.events.slot_moves);
                p.input.drop_tool |= self.events.drop_tool;
                p.gui_events.extend(self.gui_events);
                s.mouse_delta += self.mouse_delta;
                s.mouse_moved |= self.mouse_moved;
                s.mouse_move_processed |= self.mouse_move_processed;
                p.uis_mouse.extend(self.mouse_buttons);
                s.wheel.extend(self.wheel);
                s.wheel_processed |= self.wheel_processed;
                p.menu_open = self.menu_open;
                p.menu_events.extend(self.menu_events);
                p.menu.lua.extend(self.settings);
                p.reset_request |= self.reset;
                p.leave_request |= self.leave;
                p.key_taps.extend(self.key_taps);
                if self.active {
                    p.last_activity = s.time;
                }
            }
            game.swap_client(prev);
            game.shown_front();
            return self.keyboard;
        }
        let pointer = self.events.pointer.map(|pointer| game.resolve_play_pointer(pointer));
        let ray_clicks = self.events.ray_clicks.into_iter()
            .filter_map(|(pointer, button)| game.resolve_play_pointer(pointer).click.map(|(r, at)| (r, at, button)))
            .collect::<Vec<_>>();

        if let Some(s) = game.play.as_mut() {
            let p = &mut s.game;
            p.input.pointer = pointer;
            p.input.clicks.extend(self.events.clicks);
            p.input.clicks.extend(ray_clicks);
            p.input.buttons.extend(self.events.buttons);
            p.input.chat.extend(self.events.chat);
            p.input.slots.extend(self.events.slots);
            p.input.slot_moves.extend(self.events.slot_moves);
            p.input.drop_tool |= self.events.drop_tool;
            p.gui_events.extend(self.gui_events);
            if let Some(layout) = self.gui_layout {
                p.gui_layout = layout;
            }
            s.mouse_delta += self.mouse_delta;
            s.mouse_moved |= self.mouse_moved;
            s.mouse_move_processed |= self.mouse_move_processed;
            p.uis_mouse.extend(self.mouse_buttons);
            p.touch_input.extend(self.touch_input);
            s.wheel.extend(self.wheel);
            s.wheel_processed |= self.wheel_processed;
            p.menu_open = self.menu_open;
            p.menu_events.extend(self.menu_events);
            p.menu.lua.extend(self.settings);
            p.reset_request |= self.reset;
            p.leave_request |= self.leave;
            p.key_taps.extend(self.key_taps);
            if self.active {
                p.last_activity = s.time;
            }
        }

        self.keyboard
    }
}

enum EditorEdit {
    Name(Ref, String),
    Property(Ref, Ustr, Option<Variant>),
    Tree(Vec<Instance>),
    Remove(Ref),
}

struct EditorEdits {
    side: Side,
    edits: Vec<EditorEdit>,
    /// Edits made in Explorer/Properties while inspecting a specific Client
    /// window's DataModel in `multi_window` mode (`(client_id, edits)`).
    client_edits: Vec<(u64, Vec<EditorEdit>)>,
}

fn take_doc_edits(doc: &mut Document) -> Vec<EditorEdit> {
    let marks = doc.marks_for(Reader::RenderSnapshot);
    let mut edits = Vec::new();
    let mut seen_props = rustc_hash::FxHashSet::default();
    let mut seen_tree = rustc_hash::FxHashSet::default();
    if let Marks::Some(marks) = marks {
        for mark in marks {
            match mark {
                Mark::Tree(r) if seen_tree.insert(r) => {
                    if doc.exists(r) {
                        edits.push(EditorEdit::Tree(doc.dom.descendants_of(r).cloned().collect()));
                    } else {
                        edits.push(EditorEdit::Remove(r));
                    }
                }
                Mark::Prop(r, key) if seen_props.insert((r, key)) => {
                    if let Some(node) = doc.dom.get_by_ref(r) {
                        if key == "Name" {
                            edits.push(EditorEdit::Name(r, node.name.clone()));
                        } else {
                            edits.push(EditorEdit::Property(r, key, node.properties.get(&key).cloned()));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    edits
}

fn apply_doc_edits(rt: &rustudio_engine::runtime::Runtime, edits: Vec<EditorEdit>) {
    for edit in edits {
        match edit {
            EditorEdit::Name(r, name) => rt.apply_name(r, &name),
            EditorEdit::Property(r, key, Some(value)) => rt.apply_prop(r, &key, value),
            EditorEdit::Property(r, key, None) => {
                if let Some(mut w) = rt.world_mut() {
                    let d = w.dm();
                    if d.dom.get_by_ref_mut(r).and_then(|node| node.properties.remove(&key)).is_some() {
                        d.mark_prop(r, key);
                    }
                }
            }
            EditorEdit::Remove(r) => {
                // The editor's undo stack keeps its own copy, so
                // remove this subtree after Lua observes its detach.
                rt.apply_parent(r, Ref::none());
                rt.dispatch();
                if let Some(mut w) = rt.world_mut() {
                    let d = w.dm();
                    if d.dom.get_by_ref(r).is_some_and(|node| node.parent().is_none()) {
                        d.dom.destroy(r);
                        d.mark_tree(r);
                    }
                }
            }
            EditorEdit::Tree(nodes) => {
                for (index, node) in nodes.into_iter().enumerate() {
                    let r = node.referent();
                    let parent = node.parent();
                    let attach = if let Some(mut w) = rt.world_mut() {
                        let d = w.dm();
                        if parent.is_some() && !d.exists(parent) {
                            false
                        } else {
                            let new = !d.exists(r);
                            if new {
                                let builder = InstanceBuilder::new(node.class).with_referent(r)
                                    .with_name(node.name).with_prop_map(node.properties);
                                d.dom.insert(Ref::none(), builder);
                                d.mark_tree(r);
                            }
                            (new || index == 0)
                                && d.dom.get_by_ref(r).is_some_and(|node| node.parent() != parent)
                        }
                    } else {
                        false
                    };
                    if attach {
                        rt.apply_parent(r, parent);
                    }
                }
            }
        }
    }
    rt.dispatch();
}

impl EditorEdits {
    fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.client_edits.is_empty()
    }

    fn take(game: &mut Game) -> Self {
        let side = game.play.as_ref().expect("live Play presentation").showing;
        // This is the presentation document's reader. Each applied worker
        // publication advances it, so only editor changes reach simulation.
        let edits = take_doc_edits(&mut game.doc);
        let mut client_edits = Vec::new();
        if let Some(s) = game.play.as_mut().filter(|s| s.multi_window) {
            for win in &mut s.client_windows {
                let ce = take_doc_edits(&mut win.doc);
                if !ce.is_empty() {
                    client_edits.push((win.client_id, ce));
                }
            }
        }
        Self { side, edits, client_edits }
    }

    fn apply(self, game: &mut Game) {
        if !self.edits.is_empty() {
            game.with_play_side(self.side, |rt, _, _| apply_doc_edits(rt, self.edits));
        }
        if !self.client_edits.is_empty() {
            game.server_front();
            let prev = game.play.as_ref().map_or(0, |s| s.active_client);
            for (cid, edits) in self.client_edits {
                let target_idx = game
                    .play
                    .as_ref()
                    .and_then(|s| s.client_ids.iter().position(|&id| id == cid));
                if let Some(idx) = target_idx {
                    game.swap_client(idx);
                    game.with_play_side(Side::Client, |rt, _, _| apply_doc_edits(rt, edits));
                }
            }
            game.swap_client(prev);
            game.shown_front();
        }
    }
}

impl Publication {
    fn capture(
        game: &mut Game,
        sources: &mut SnapshotSources,
        end_test: Option<String>,
        updated: bool,
        publish_ui: Option<Box<dyn FnOnce() + Send>>,
    ) -> Self {
        let frame = if game.play.is_none() {
            PublishedFrame::Stopped
        } else if !updated {
            PublishedFrame::Reuse
        } else {
            let (chat_on, topbar_inset) = game.play_topbar();
            let (backpack_on, emotes_on, settings) = game.with_play_side(Side::Client, |rt, _, _| {
                let (backpack_on, emotes_on) = rt.world_mut().map_or((true, true), |w| {
                    (!w.core_gui_off.contains("Backpack"), !w.core_gui_off.contains("EmotesMenu"))
                });
                let settings = crate::play::game::game_menu::user_game_settings(&rt.lua);
                (backpack_on, emotes_on, settings)
            }).unwrap_or((true, true, None));
            let status = game.play_status().unwrap_or_default();
            let (
                showing,
                client_count,
                viewed_client,
                multi_client,
                multi_window,
                focused_client,
                client_ids,
                client_names,
                time,
                mouse_behavior,
                mouse_icon,
                camera_scriptable,
                cursor_image,
                clickable,
                kicked,
                close_done,
                core_scripts_active,
                flashes,
                view,
                snapshot,
            ) = {
                let s = game.play.as_ref().expect("live Play publication");
                let skip = s.physics_skip();
                let skip = match s.showing {
                    Side::Server => skip.clone(),
                    Side::Client => skip.iter().filter_map(|r| s.map.s2c.get(r).copied()).collect(),
                };
                let view = PlayView {
                    has_character: game.play_has_character(),
                    skip,
                    chat_on,
                    topbar_inset,
                    backpack_on,
                    emotes_on,
                    hotbar: game.play_hotbar(),
                    status,
                    settings,
                };
                let server_id = (s.showing == Side::Client).then(|| s.other_doc_id()).flatten();
                let map = |r| s.map.s2c.get(&r).copied();
                let server = server_id.map(|id| (id, &map as &dyn Fn(Ref) -> Option<Ref>));
                let mut snapshot = sources.main.capture_with_server(&mut game.doc, &game.cam, server);
                if snapshot.replaces_document() {
                    let rekey = match (sources.last_main, s.showing) {
                        (None, Side::Server) => {
                            if s.server_is_edit_identity {
                                Some(crate::play::workspace_identity_rekey(&game.doc))
                            } else {
                                s.edit_to_server.clone()
                            }
                        }
                        (None, Side::Client) => {
                            if s.server_is_edit_identity {
                                Some(s.map.s2c.clone())
                            } else {
                                s.edit_to_server.as_ref().map(|e2s| {
                                    e2s.iter()
                                        .filter_map(|(&er, &sr)| s.map.s2c.get(&sr).map(|&cr| (er, cr)))
                                        .collect()
                                })
                            }
                        }
                        (Some((Side::Server, _)), Side::Client) => Some(s.map.s2c.clone()),
                        (Some((Side::Client, _)), Side::Server) => Some(s.map.c2s.clone()),
                        (Some((prev_side, prev_cli)), side)
                            if prev_side == side && prev_cli == s.viewed_client =>
                        {
                            Some(crate::play::workspace_identity_rekey(&game.doc))
                        }
                        _ => None,
                    };
                    if let Some(rekey) = rekey {
                        snapshot = snapshot.with_rekey(rekey);
                    }
                }
                sources.last_main = Some((s.showing, s.viewed_client));
                (
                    s.showing,
                    s.client_count,
                    s.viewed_client,
                    s.multi_client,
                    s.multi_window,
                    s.focused_client,
                    s.client_ids.clone(),
                    s.client_names.clone(),
                    s.time,
                    s.mouse_behavior,
                    s.mouse_icon,
                    s.camera_scriptable,
                    s.cursor_image.clone(),
                    s.game.clickable,
                    s.game.kicked.clone(),
                    s.close_done,
                    s.game.core_scripts_active,
                    s.game.flashes.clone(),
                    view,
                    snapshot,
                )
            };
            let mut client_frames = Vec::new();
            if multi_window {
                sources.clients.retain(|cid, _| client_ids.contains(cid));
                if client_count > 0 {
                    game.server_front();
                    let server_doc_id = game.doc.id;
                    let fallback_cam = game.cam.clone();
                    let prev_active = game.play.as_ref().map_or(0, |s| s.active_client);
                    for idx in 0..client_count {
                        game.swap_client(idx);
                        if let Some(s) = game.play.as_mut() {
                            let client_id = client_ids.get(idx).copied().unwrap_or((idx + 1) as u64);
                            let name = s
                                .client_names
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| format!("Player{}", idx + 1));
                            let has_character = s.character.as_ref().is_some_and(|c| !c.dead);
                            let mb = s.mouse_behavior;
                            let mi = s.mouse_icon;
                            let ci = s.cursor_image.clone();
                            let cl = s.game.clickable;
                            let kk = s.game.kicked.clone();
                            let csa = s.game.core_scripts_active;
                            let (chat_on, topbar_inset) = s
                                .client
                                .as_ref()
                                .and_then(|c| c.world.as_ref())
                                .map_or((true, None), |w| (!w.core_gui_off.contains("Chat"), w.topbar_inset));
                            let fl = s.game.flashes.clone();
                            let src = sources.clients.entry(client_id).or_default();
                            let needs_snapshot = s.bg_stepped || !src.has_captured();
                            let map_ref = &s.map.s2c;
                            let lookup = |r: Ref| map_ref.get(&r).copied();
                            if let Some(cd) = s.other_doc.as_mut() {
                                let snap = if needs_snapshot {
                                    let cam = Game::camera_from_doc(cd).unwrap_or_else(|| fallback_cam.clone());
                                    Some(src.capture_with_server(
                                        cd,
                                        &cam,
                                        Some((server_doc_id, &lookup as &dyn Fn(Ref) -> Option<Ref>)),
                                    ))
                                } else {
                                    None
                                };
                                client_frames.push(ClientWindowFrame {
                                    client_id,
                                    name,
                                    snapshot: snap,
                                    mouse_behavior: mb,
                                    mouse_icon: mi,
                                    cursor_image: ci,
                                    clickable: cl,
                                    kicked: kk,
                                    core_scripts_active: csa,
                                    chat_on,
                                    topbar_inset,
                                    flashes: fl,
                                    has_character,
                                });
                            }
                        }
                    }
                    game.swap_client(prev_active);
                    game.shown_front();
                }
            }
            PublishedFrame::Updated(Presentation {
                snapshot,
                view,
                time,
                showing,
                client_count,
                viewed_client,
                multi_client,
                multi_window,
                focused_client,
                client_ids,
                client_names,
                client_frames,
                mouse_behavior,
                mouse_icon,
                camera_scriptable,
                cursor_image,
                clickable,
                kicked,
                close_done,
                core_scripts_active,
                flashes,
            })
        };
        Self {
            frame,
            log: std::mem::take(&mut game.log),
            end_test,
            scopes: rustudio_core::bench::take_sections(),
            follow_local_input: std::mem::take(&mut game.play_input_pose_due),
            publish_ui,
            terrain_lod: game.mesh_terrain_lod(),
        }
    }

    fn apply(self, game: &mut Game, receiver: &mut SnapshotReceiver, host: &mut dyn GameHost) {
        let _ = self.apply_with_keep_old(game, receiver, host, false);
    }

    fn apply_with_keep_old(
        self,
        game: &mut Game,
        receiver: &mut SnapshotReceiver,
        host: &mut dyn GameHost,
        keep_old: bool,
    ) -> Option<Document> {
        game.append_play_output(self.log);
        game.terrain_lod_meshes.extend(self.terrain_lod);
        for (name, amount, calls) in self.scopes {
            rustudio_core::bench::add(name, amount, calls);
        }
        let frame = match self.frame {
            PublishedFrame::Updated(frame) => frame,
            PublishedFrame::Reuse => return None,
            PublishedFrame::Stopped => {
                game.stop_play(host);
                if let Some(value) = self.end_test {
                    host.end_test(value, &game.log);
                }
                return None;
            }
        };
        let src_doc_id = frame.snapshot.source_document_id();
        let editor_camera = (frame.showing == Side::Server).then(|| game.cam.clone());
        let replaced_doc = frame
            .snapshot
            .apply(receiver, &mut game.doc, &mut game.cam)
            .expect("Play publications arrive in order");
        rustudio_engine::gui::alias_styled_doc(game.doc.id, src_doc_id);
        if let Some(camera) = editor_camera {
            game.cam = camera;
        }
        let _ = game.doc.marks_for(Reader::RenderSnapshot);
        if let Some(publish) = self.publish_ui {
            publish();
        }
        let mut dropped_wins: Vec<crate::play::ClientWindowState> = Vec::new();
        {
            let s = game.play.as_mut().expect("Play presentation retained");
            let had_windows = !s.client_windows.is_empty();
            s.showing = frame.showing;
            s.client_count = frame.client_count;
            s.viewed_client = frame.viewed_client;
            s.multi_client = frame.multi_client;
            s.multi_window = frame.multi_window;
            s.client_ids = frame.client_ids;
            s.client_names = frame.client_names;
            if frame.multi_window {
                let mut existing: rustc_hash::FxHashMap<u64, crate::play::ClientWindowState> = s
                    .client_windows
                    .drain(..)
                    .map(|w| (w.client_id, w))
                    .collect();
                let mut newly_added_idx: Option<usize> = None;
                for (idx, cf) in frame.client_frames.into_iter().enumerate() {
                    let is_new = !existing.contains_key(&cf.client_id);
                    let mut win = existing
                        .remove(&cf.client_id)
                        .unwrap_or_else(|| {
                            let mut w = crate::play::ClientWindowState::new(cf.client_id, cf.name.clone());
                            w.full_quality = s.default_full_quality;
                            w
                        });
                    if is_new && had_windows {
                        win.focus_requested = true;
                        newly_added_idx = Some(idx);
                    }
                    win.name = cf.name;
                    if let Some(snap) = cf.snapshot {
                        let src_doc_id = snap.source_document_id();
                        if let Ok(Some((old_win_doc, _))) = snap.apply(&mut win.receiver, &mut win.doc, &mut win.cam) {
                            egui_wgpu::prewarm::drop_later(old_win_doc);
                        }
                        let _ = win.doc.marks_for(Reader::RenderSnapshot);
                        rustudio_engine::gui::alias_styled_doc(win.doc.id, src_doc_id);
                    }
                    win.mouse_behavior = cf.mouse_behavior;
                    win.mouse_icon = cf.mouse_icon;
                    win.cursor_image = cf.cursor_image;
                    win.clickable = cf.clickable;
                    win.kicked = cf.kicked;
                    win.core_scripts_active = cf.core_scripts_active;
                    win.chat_on = cf.chat_on;
                    win.topbar_inset = cf.topbar_inset;
                    win.flashes = cf.flashes;
                    win.has_character = cf.has_character;
                    s.client_windows.push(win);
                }
                dropped_wins.extend(existing.into_values());
                if !had_windows && !s.client_windows.is_empty() {
                    s.focused_client = frame.focused_client;
                } else if let Some(idx) = newly_added_idx {
                    s.focused_client = Some(idx);
                } else {
                    s.focused_client = s.focused_client.filter(|&i| i < s.client_windows.len());
                }
                s.inspected_client = s.inspected_client.filter(|&i| i < s.client_windows.len());
            } else {
                s.focused_client = frame.focused_client;
                s.inspected_client = None;
            }
            s.time = frame.time;
            s.mouse_behavior = frame.mouse_behavior;
            s.mouse_icon = frame.mouse_icon;
            s.camera_scriptable = frame.camera_scriptable;
            s.cursor_image = frame.cursor_image;
            s.game.clickable = frame.clickable;
            s.game.kicked = frame.kicked;
            s.close_done = frame.close_done;
            s.game.core_scripts_active = frame.core_scripts_active;
            s.game.flashes = frame.flashes;
            s.presentation = Some(frame.view);
            // Track the inverse mapping back to `saved_doc` so Stop Play can
            // seamlessly rekey back to Edit mode too.
            if let Some((_, ref rekey_map)) = replaced_doc {
                match rekey_map {
                    Some(map) => {
                        let is_id = map.iter().all(|(a, b)| a == b);
                        if s.current_is_edit_identity {
                            if !is_id {
                                s.current_to_edit = Some(map.iter().map(|(&old, &new)| (new, old)).collect());
                                s.current_is_edit_identity = false;
                            }
                        } else if let Some(prev_to_edit) = s.current_to_edit.take() {
                            if is_id {
                                s.current_to_edit = Some(prev_to_edit);
                            } else {
                                let mut next = rustc_hash::FxHashMap::with_capacity_and_hasher(
                                    map.len(),
                                    Default::default(),
                                );
                                for (&old, &new) in map {
                                    if let Some(&edit) = prev_to_edit.get(&old) {
                                        next.insert(new, edit);
                                    }
                                }
                                s.current_to_edit = Some(next);
                            }
                        }
                    }
                    None => {
                        s.current_is_edit_identity = false;
                        s.current_to_edit = None;
                    }
                }
            }
        }
        if !dropped_wins.is_empty() {
            if let (Some(r), Some(rs)) = (game.renderer.as_mut(), game.render_state.as_ref()) {
                for mut win in dropped_wins {
                    win.draw_cache.forget_skin_slots(r);
                    r.drop_extra_viewport(rs, win.client_id);
                }
            }
        }
        if let Some((old_doc, rekey_map)) = replaced_doc {
            game.apply_rekeyed_document(old_doc, rekey_map, keep_old, host)
        } else {
            None
        }
    }
}

impl Game {
    /// On for Play and Run; `RUSTUDIO_PLAY_WORKER=0` steps on the main
    /// thread. A `--fixed-dt` replay steps directly unless it is set to 1:
    /// the worker's GUI boxes reach scripts a step later than direct ones.
    pub fn use_gameplay_worker(&self) -> bool {
        match std::env::var("RUSTUDIO_PLAY_WORKER").as_deref() {
            Ok("0") => false,
            Ok("1") => true,
            // Enabled on Desktop and Android (COW PropMap sharing, stripped
            // CorePackages in the presentation mirror, and discarded worker
            // `saved_doc` keep mobile RAM tight while pipelining gameplay +
            // rendering and keeping `android_main` ANR-free).
            _ => !cfg!(target_os = "ios") && self.fixed_dt.is_none(),
        }
    }

    /// True while a non-blocking background Play startup is in flight.
    pub fn is_play_starting(&self) -> bool {
        self.play_starting.is_some()
    }

    /// Cancels an in-flight non-blocking Play startup without blocking the UI thread.
    pub fn cancel_play_start(&mut self) {
        if let Some(PendingPlayStart(pending)) = self.play_starting.take() {
            if let PendingPlayStartInner::WaitWorker { worker, .. } = pending {
                // Join/drop the booting worker off the UI thread so cancelling
                // mid-startup never stalls input handling.
                let _ = thread::Builder::new()
                    .name("play-cancel-drop".into())
                    .spawn(move || drop(worker));
            }
        }
    }

    /// Starts a session whose live DataModels stay on the gameplay worker.
    /// The edit document remains local; its copy only seeds the session.
    pub fn start_play_threaded(&mut self, mode: RunMode, host: &mut dyn GameHost, clear: bool, live_ids: Option<(u64, u64)>) {
        self.start_play_threaded_inner(mode, None, host, clear, live_ids);
    }

    /// Starts a multi-client (`Server & Clients`) session on the gameplay worker (`0..=8` clients).
    pub fn start_play_multi_threaded(&mut self, client_count: usize, host: &mut dyn GameHost, clear: bool, live_ids: Option<(u64, u64)>) {
        self.start_play_threaded_inner(RunMode::Play, Some(client_count.min(8)), host, clear, live_ids);
    }

    /// Non-blocking Play start for interactive Studio sessions (avoids Android ANR
    /// and desktop UI freezes during avatar check, CoreScripts decode, Physics init,
    /// and initial script compilation). Call [`poll_play_start`] each frame.
    pub fn start_play_threaded_async(
        &mut self,
        mode: RunMode,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
    ) {
        self.begin_play_threaded_async(mode, None, host, clear, live_ids, false);
    }

    /// Non-blocking multi-client (`Server & Clients`) Play start.
    pub fn start_play_multi_threaded_async(
        &mut self,
        client_count: usize,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        self.begin_play_threaded_async(RunMode::Play, Some(client_count.min(8)), host, clear, live_ids, default_hq);
    }

    fn begin_play_threaded_async(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        if self.play.is_some() || self.play_starting.is_some() {
            return;
        }
        self.edit_audio.stop_playback();
        let wait_account = mode == RunMode::Play && multi_clients.is_none();
        if wait_account {
            let max = if cfg!(any(target_os = "android", target_os = "ios")) {
                std::time::Duration::from_secs(6)
            } else {
                std::time::Duration::from_secs(20)
            };
            let started = rustudio_core::time::Instant::now();
            let (logs, ready) = self.account.poll_settle_for_play(started, max, true);
            for (level, text) in logs {
                self.push_log(level, text);
            }
            if !ready {
                self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitAccount {
                    mode,
                    multi_clients,
                    clear,
                    live_ids,
                    started,
                    max,
                    default_hq,
                }));
                return;
            }
        }
        self.spawn_play_worker_async(mode, multi_clients, host, clear, live_ids, default_hq);
    }

    /// Advances an in-flight async Play startup without blocking. Returns `true`
    /// while startup is still in progress (caller should keep repainting).
    pub fn poll_play_start(&mut self, host: &mut dyn GameHost) -> bool {
        let Some(PendingPlayStart(pending)) = self.play_starting.take() else {
            return false;
        };
        match pending {
            PendingPlayStartInner::WaitAccount {
                mode,
                multi_clients,
                clear,
                live_ids,
                started,
                max,
                default_hq,
            } => {
                let (logs, ready) = self.account.poll_settle_for_play(started, max, true);
                for (level, text) in logs {
                    self.push_log(level, text);
                }
                if !ready {
                    self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitAccount {
                        mode,
                        multi_clients,
                        clear,
                        live_ids,
                        started,
                        max,
                        default_hq,
                    }));
                    return true;
                }
                self.spawn_play_worker_async(mode, multi_clients, host, clear, live_ids, default_hq);
                self.play_starting.is_some()
            }
            PendingPlayStartInner::WaitWorker {
                mode,
                clear,
                default_hq,
                worker,
                startup_rx,
            } => match startup_rx.try_recv() {
                Ok((startup, source)) => {
                    self.finish_play_worker_startup(mode, clear, default_hq, worker, startup, source, host);
                    false
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitWorker {
                        mode,
                        clear,
                        default_hq,
                        worker,
                        startup_rx,
                    }));
                    true
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error("Play worker stopped during startup");
                    false
                }
            },
        }
    }

    fn spawn_play_worker_common(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        live_ids: Option<(u64, u64)>,
    ) -> Result<(PlayWorker, Receiver<(Publication, SnapshotSources)>), String> {
        // Share immutable property maps via COW before cloning so the edit
        // document, worker DataModels, and mirror do not duplicate payloads.
        self.doc.dom.share_properties();
        let mut doc = Document::from_play_dom(self.doc.dom.clone(), self.doc.title.clone());
        doc.kind = self.doc.kind;
        doc.path.clone_from(&self.doc.path);
        doc.cloud.clone_from(&self.doc.cloud);
        let cam = self.cam.clone();
        let account = self.account.play_copy();
        let play_rig = self.play_rig;
        let play_here = self.play_here;
        let show_client = self.play_shows_client;
        let keep_game_settings = self.keep_game_settings;
        let fixed_dt = self.fixed_dt;
        // The view and the simulated device as Play starts: client scripts
        // that start with it (the PlayerModule) read the device's input
        // before the first frame's input reaches the worker.
        let (viewport_rect, native_safe_insets, device, input_flip, controller_on) = (
            self.viewport_rect,
            self.native_safe_insets,
            self.device.clone(),
            self.input_flip,
            self.controller_on,
        );
        let teleport = self.teleport_to.take();
        if teleport.is_none() {
            self.play_origin = live_ids;
        }

        let multi_window = multi_clients.is_some() && self.render_state.is_some() && self.allow_multi_window;
        let worker = PlayWorker::spawn(host.play_worker_host(), move |game, worker_host| {
            game.is_play_worker_game = true;
            game.doc = doc;
            game.teleport_to = teleport;
            game.cam = cam;
            game.account = account;
            game.play_rig = play_rig;
            game.play_here = play_here;
            // In multi-window Server & Clients mode, the main Studio window
            // stays on Server permanently while each Client has its own OS window.
            game.play_shows_client = show_client && !multi_window;
            game.keep_game_settings = keep_game_settings;
            game.fixed_dt = fixed_dt;
            game.viewport_rect = viewport_rect;
            game.native_safe_insets = native_safe_insets;
            game.device = device;
            game.input_flip = input_flip;
            game.controller_on = controller_on;
            if let Some(n) = multi_clients {
                game.start_play_multi(n, worker_host, false, live_ids);
                if multi_window {
                    game.server_front();
                    if let Some(s) = game.play.as_mut() {
                        s.multi_window = true;
                        s.showing = Side::Server;
                        s.focused_client = (n > 0).then_some(0);
                    }
                    game.sync_audio_mutes();
                    game.shown_front();
                }
            } else {
                game.start_play(mode, worker_host, false, live_ids);
            }
            // Free the worker's throwaway copy of the edit DOM immediately;
            // the main thread holds the real `saved_doc` restored on Stop.
            if let Some(s) = game.play.as_mut() {
                s.discard_worker_saved_dom();
            }
        })
        .map_err(|err| err.to_string())?;
        let startup_rx = worker
            .submit(|game, host| {
                let mut source = SnapshotSources::default();
                let ui = host.hooks.capture_play_ui(game);
                (Publication::capture(game, &mut source, None, true, ui), source)
            })
            .map_err(|_| "Play worker stopped during startup".to_string())?;
        Ok((worker, startup_rx))
    }

    fn spawn_play_worker_async(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
        default_hq: bool,
    ) {
        match self.spawn_play_worker_common(mode, multi_clients, host, live_ids) {
            Ok((worker, startup_rx)) => {
                self.play_starting = Some(PendingPlayStart(PendingPlayStartInner::WaitWorker {
                    mode,
                    clear,
                    default_hq,
                    worker,
                    startup_rx,
                }));
            }
            Err(err) => {
                self.warn(format!("Play worker could not start ({err})"));
                if let Some(n) = multi_clients {
                    self.start_play_multi(n, host, clear, live_ids);
                } else {
                    self.start_play(mode, host, clear, live_ids);
                }
            }
        }
    }

    fn finish_play_worker_startup(
        &mut self,
        mode: RunMode,
        clear: bool,
        default_hq: bool,
        worker: PlayWorker,
        startup: Publication,
        source: SnapshotSources,
        host: &mut dyn GameHost,
    ) {
        if clear {
            self.log.clear();
            self.log_cleared = true;
            self.log_drained = 0;
        }
        if matches!(startup.frame, PublishedFrame::Stopped) {
            self.append_play_output(startup.log);
            return;
        }
        self.play_here = None;
        let saved_sel = self.doc.selection.clone();
        // Keep `self.doc` installed during `startup.apply_with_keep_old` so
        // `Scene::rekey_and_diff` diffs directly from the live Edit Document to
        // the Play mirror without rebuilding 70k GPU parts or the lightgrid.
        let mut session = PlaySession::new(mode, Document::placeholder(), self.cam.clone(), saved_sel);
        session.current_is_edit_identity = true;
        self.play = Some(session);
        let mut receiver = SnapshotReceiver::default();
        #[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(unused_mut))]
        let mut saved_doc = startup
            .apply_with_keep_old(self, &mut receiver, host, true)
            .unwrap_or_else(|| std::mem::replace(&mut self.doc, Document::placeholder()));
        #[cfg(any(target_os = "ios", target_os = "android"))]
        let spilled_saved_blobs = if saved_doc.dom.len() > 2000 {
            static SPILL_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
            let seq = SPILL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let spill_path = rustudio_core::paths::state()
                .join(format!("play-threaded-saved-doc-{}-{seq}.spill", std::process::id()));
            match saved_doc.spill_heavy_blobs(&spill_path) {
                Ok(s) => {
                    rustudio_core::platform::log_memory(&format!(
                        "play(threaded): spilled {} MiB of saved_doc blobs ({} props, kept {})",
                        s.total_bytes >> 20,
                        s.spilled_props,
                        s.kept_props,
                    ));
                    Some(s)
                }
                Err(e) => {
                    rustudio_core::platform::log_memory(&format!(
                        "play(threaded): failed to spill saved_doc blobs: {e}"
                    ));
                    None
                }
            }
        } else {
            None
        };
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        let spilled_saved_blobs: Option<rustudio_core::doc::SpilledBlobs> = None;

        if let Some(s) = self.play.as_mut() {
            s.saved_doc = Some(saved_doc);
            s.spilled_saved_blobs = spilled_saved_blobs;
        }
        if default_hq {
            if let Some(s) = self.play.as_mut() {
                s.default_full_quality = true;
                s.server_full_quality = true;
                for w in &mut s.client_windows {
                    w.full_quality = true;
                }
            }
        }
        self.play_thread = Some(ThreadedPlay {
            worker,
            pending: None,
            source: Some(source),
            receiver,
            follow_local_input: false,
            worker_overrunning: false,
            deferred_dt: 0.0,
            queued_edits: None,
        });
    }

    fn start_play_threaded_inner(
        &mut self,
        mode: RunMode,
        multi_clients: Option<usize>,
        host: &mut dyn GameHost,
        clear: bool,
        live_ids: Option<(u64, u64)>,
    ) {
        if self.play.is_some() || self.play_starting.is_some() {
            return;
        }
        self.edit_audio.stop_playback();
        if mode == RunMode::Play && multi_clients.is_none() {
            for (level, text) in self.account.settle_for_play(std::time::Duration::from_secs(20), true) {
                self.push_log(level, text);
            }
        }
        let (worker, startup_rx) = match self.spawn_play_worker_common(mode, multi_clients, host, live_ids) {
            Ok(pair) => pair,
            Err(err) => {
                self.warn(format!("Play worker could not start ({err})"));
                return if let Some(n) = multi_clients {
                    self.start_play_multi(n, host, clear, live_ids)
                } else {
                    self.start_play(mode, host, clear, live_ids)
                };
            }
        };
        let Ok((startup, source)) = startup_rx.recv() else {
            self.error("Play worker stopped during startup");
            return;
        };
        self.finish_play_worker_startup(mode, clear, false, worker, startup, source, host);
    }

    /// Joins the preceding publication only at the display boundary. The
    /// next step runs while the viewport reads the completed mirror.
    pub(crate) fn threaded_step(&mut self, keyboard: PlayKeyboard, dt: f32, host: &mut dyn GameHost) {
        let Some(mut threaded) = self.play_thread.take() else { return };
        let taken = EditorEdits::take(self);
        let has_editor_edits = !taken.is_empty();
        threaded.queue_edits(taken);
        // The viewport applies TextBox edits using the mirrored Text and its
        // local caret. Publish a queued edit before the viewport edits again
        // so it cannot apply that caret to the preceding Text.
        let textbox_edit = self.play.as_ref().is_some_and(|play| {
            play.game.gui_events.iter().any(|event| matches!(event, GuiEvent::TextBoxUpdate { .. }))
                || (play.multi_window
                    && play.client_windows.iter().any(|w| {
                        w.pending_gui_events
                            .iter()
                            .any(|event| matches!(event, GuiEvent::TextBoxUpdate { .. }))
                    }))
        });
        // A fixed-step replay also joins every preceding step. Otherwise wait
        // up to 33 ms for a normal step so 60-240 Hz gameplay never triggers
        // false frame-reuse/double-dt judder on 16-25 ms frames; if a heavy
        // startup/join step overruns 33 ms, switch to non-blocking polling
        // (0 ms wait) until that job delivers so the viewport and UI stay smooth.
        let budget = std::time::Duration::from_millis(33);
        let join = if textbox_edit || has_editor_edits || self.fixed_dt.is_some() {
            Join::Block
        } else if threaded.worker_overrunning {
            Join::Poll
        } else {
            Join::Upto(budget)
        };
        match threaded.receive(self, host, join) {
            Receive::Available => {}
            Receive::Pending => {
                threaded.deferred_dt = (threaded.deferred_dt + dt).min(rustudio_core::mech::MAX_FRAME_DT);
                rustudio_core::bench::add("gameplay_reused_frames", 0.0, 1);
                self.play_thread = Some(threaded);
                return;
            }
            Receive::Stopped => return,
        }
        let dt = (dt + std::mem::take(&mut threaded.deferred_dt)).min(rustudio_core::mech::MAX_FRAME_DT);
        let wait_for_publication =
            (!threaded.worker_overrunning && std::mem::take(&mut threaded.follow_local_input))
                || textbox_edit
                || has_editor_edits;
        let edits = threaded.queued_edits.take().expect("edits scanned at this boundary");
        let input = Input::take(self, keyboard, edits);
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let pending = threaded.worker.submit(move |game, worker_host| {
            let started = std::time::Instant::now();
            let updated = {
                let _tick = rustudio_core::bench::scope("gameplay_step");
                game.poll_assets();
                let keyboard = input.apply(game);
                let updated = game.step_play(dt, worker_host, &keyboard, true);
                game.update_close_state();
                updated
            };
            let _capture = rustudio_core::bench::scope("gameplay_capture");
            let ui = updated.then(|| worker_host.hooks.capture_play_ui(game)).flatten();
            let frame = Publication::capture(game, &mut source, worker_host.end_test.take(), updated, ui);
            if rustudio_core::motion_trace::on() {
                rustudio_core::motion_trace::record('W', format_args!("{:.3} {dt:.6} {}", started.elapsed().as_secs_f64() * 1000.0, u8::from(updated)));
            }
            drop(_capture);
            (frame, source)
        });
        match pending {
            Ok(pending) => {
                threaded.pending = Some(pending);
                // InputBegan was delivered while the last viewport drew.
                // Give the following RenderStepped's pose and camera the
                // next presentation slot instead of queueing it one deeper.
                if !wait_for_publication || matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
                    self.play_thread = Some(threaded);
                }
            }
            Err(_) => {
                self.error("Play worker stopped before accepting its next frame");
                self.stop_play(host);
            }
        }
    }

    pub(crate) fn threaded_luau(&mut self, side: Side, code: &str, identity: u8) -> Option<String> {
        let edits = EditorEdits::take(self);
        let worker = self.play_thread.as_mut()?;
        worker.queue_edits(edits);
        let edits = worker.queued_edits.take().expect("edits scanned before Lua command");
        let code = code.to_owned();
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            game.run_luau_as(side, &code, identity)
        })
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    pub(crate) fn threaded_luau_client(&mut self, client_idx: usize, code: &str, identity: u8) -> Option<String> {
        let edits = EditorEdits::take(self);
        let worker = self.play_thread.as_mut()?;
        worker.queue_edits(edits);
        let edits = worker.queued_edits.take().expect("edits scanned before Lua command");
        let code = code.to_owned();
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            game.run_luau_client_as(client_idx, &code, identity)
        })
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    /// Runs `f` on the Play worker's game (editor edits flushed to it
    /// first, as for a Luau command) and waits for its answer. None when
    /// Play isn't threaded or the worker is gone.
    pub(crate) fn on_play_worker<R: Send + 'static>(&mut self, f: impl FnOnce(&mut Game) -> R + Send + 'static) -> Option<R> {
        self.play_thread.as_ref()?;
        let edits = EditorEdits::take(self);
        let worker = self.play_thread.as_mut()?;
        worker.queue_edits(edits);
        let edits = worker.queued_edits.take().expect("edits scanned before the call");
        worker.worker.submit(move |game, _| {
            edits.apply(game);
            f(game)
        })
            .and_then(|reply| reply.recv()).ok()
    }

    pub(crate) fn threaded_status(&self) -> Option<String> {
        self.play.as_ref()?.presentation.as_ref().map(|view| view.status.clone())
    }
}

/// How long `ThreadedPlay::receive` waits for the step in flight.
#[derive(Clone, Copy)]
enum Join {
    Block,
    Upto(std::time::Duration),
    Poll,
}

enum Receive {
    Available,
    Pending,
    Stopped,
}

impl ThreadedPlay {
    fn queue_edits(&mut self, edits: EditorEdits) {
        if let Some(queued) = &mut self.queued_edits {
            debug_assert_eq!(queued.side, edits.side);
            queued.edits.extend(edits.edits);
            queued.client_edits.extend(edits.client_edits);
        } else {
            self.queued_edits = Some(edits);
        }
    }

    fn receive(&mut self, main: &mut Game, host: &mut dyn GameHost, wait: Join) -> Receive {
        if let Some(pending) = self.pending.as_ref() {
            let _join = rustudio_core::bench::scope("gameplay_publish_wait");
            let result = match wait {
                Join::Block => pending.recv().ok(),
                Join::Poll => match pending.try_recv() {
                    Ok(frame) => Some(frame),
                    Err(mpsc::TryRecvError::Empty) => {
                        rustudio_core::bench::add("gameplay_wait_timeouts", 0.0, 1);
                        return Receive::Pending;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => None,
                },
                Join::Upto(budget) => match pending.recv_timeout(budget) {
                    Ok(frame) => Some(frame),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        self.worker_overrunning = true;
                        rustudio_core::bench::add("gameplay_wait_timeouts", 0.0, 1);
                        return Receive::Pending;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                },
            };
            drop(_join);
            self.worker_overrunning = false;
            self.pending = None;
            let Some((frame, source)) = result else {
                main.error("Play worker stopped before publishing its frame");
                main.stop_play(host);
                return Receive::Stopped;
            };
            self.source = Some(source);
            self.follow_local_input |= frame.follow_local_input;
            frame.apply(main, &mut self.receiver, host);
        }
        if main.play.is_some() { Receive::Available } else { Receive::Stopped }
    }
}

impl Game {
    pub(super) fn show_worker_target(&mut self, side: Side, client_idx: usize, host: &mut dyn GameHost) {
        let Some(mut threaded) = self.play_thread.take() else { return };
        threaded.queue_edits(EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before side change");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            game.show_play_target(side, client_idx, worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before changing sides");
            self.stop_play(host);
            return;
        };
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
        }
    }

    pub(super) fn add_worker_client(&mut self, host: &mut dyn GameHost) -> Option<usize> {
        let Some(mut threaded) = self.play_thread.take() else { return None };
        threaded.queue_edits(EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return None;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before adding client");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            let _ = game.add_play_client(worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before adding client");
            self.stop_play(host);
            return None;
        };
        let prev_count = self.play.as_ref().map_or(0, |s| s.client_count);
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
            let now_count = self.play.as_ref().map_or(0, |s| s.client_count);
            if now_count > prev_count {
                return Some(now_count - 1);
            }
        }
        None
    }

    pub(super) fn remove_worker_client(&mut self, idx: usize, host: &mut dyn GameHost) -> bool {
        let Some(mut threaded) = self.play_thread.take() else { return false };
        threaded.queue_edits(EditorEdits::take(self));
        if !matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            return false;
        }
        let edits = threaded.queued_edits.take().expect("edits scanned before removing client");
        let mut source = threaded.source.take().expect("last snapshot was applied");
        let prev_count = self.play.as_ref().map_or(0, |s| s.client_count);
        let Ok(reply) = threaded.worker.submit(move |game, worker_host| {
            edits.apply(game);
            let _ = game.remove_play_client(idx, worker_host);
            let ui = worker_host.hooks.capture_play_ui(game);
            (Publication::capture(game, &mut source, None, true, ui), source)
        }) else {
            self.error("Play worker stopped before removing client");
            self.stop_play(host);
            return false;
        };
        threaded.pending = Some(reply);
        if matches!(threaded.receive(self, host, Join::Block), Receive::Available) {
            self.play_thread = Some(threaded);
            let now_count = self.play.as_ref().map_or(0, |s| s.client_count);
            return now_count < prev_count;
        }
        false
    }

    pub fn has_play_worker(&self) -> bool {
        self.play_thread.is_some()
    }

    pub fn queue_play_side(
        &mut self,
        side: Side,
        run: impl FnOnce(
            &rustudio_engine::runtime::Runtime,
            Option<&Document>,
            &mut rustudio_engine::replicate::RepMap,
        ) + Send + 'static,
    ) {
        if let Some(threaded) = self.play_thread.as_ref() {
            let _ = threaded.worker.post(move |game, _| {
                game.with_play_side(side, run);
            });
        } else {
            self.with_play_side(side, run);
        }
    }

    pub(crate) fn worker_physics_report(&self) -> Option<(serde_json::Value, serde_json::Value)> {
        self.play_thread.as_ref()?.worker.submit(|game, _| game.physics_report())
            .and_then(|reply| reply.recv()).ok().flatten()
    }

    pub(crate) fn worker_lua_profile(&self, frames: f64) -> Option<serde_json::Value> {
        let worker = &self.play_thread.as_ref()?.worker;
        let rows = worker.submit(|_, _| rustudio_core::bench::take_lua())
            .and_then(|reply| reply.recv()).ok()?;
        Some(serde_json::json!(rows.into_iter().take(30)
            .map(|(label, ms, calls)| serde_json::json!({
                "what": label, "ms_per_frame": ms / frames, "calls": calls,
            })).collect::<Vec<_>>()))
    }

    /// The worker's engine calls from Lua (the bench's `api`, slowest first),
    /// and its RUSTUDIO_API_SITES file.
    pub(crate) fn worker_api_profile(&self, frames: f64) -> Option<serde_json::Value> {
        let worker = &self.play_thread.as_ref()?.worker;
        let rows = worker.submit(move |_, _| {
            rustudio_core::bench::write_sites(frames as usize);
            rustudio_core::bench::take_api()
        }).and_then(|reply| reply.recv()).ok()?;
        Some(serde_json::json!(rows.into_iter().take(30)
            .map(|(label, ms, calls)| serde_json::json!({
                "what": label, "ms_per_frame": ms / frames, "calls": calls,
            })).collect::<Vec<_>>()))
    }
}

impl Game {
    /// Begins the close (Stop) on the gameplay worker, where the runtimes are.
    pub(crate) fn begin_close_worker(&mut self) {
        let Some(t) = self.play_thread.as_mut() else { return };
        if let Ok(Ok(logs)) = t
            .worker
            .submit(|game, worker_host| {
                game.begin_close(worker_host);
                std::mem::take(&mut game.log)
            })
            .map(|reply| reply.recv())
        {
            self.append_play_output(logs);
        }
    }

    pub(super) fn stop_play_worker(&mut self) {
        let Some(worker) = self.play_thread.take() else { return };
        if let Some(Ok((publication, _))) = worker.pending.map(|reply| reply.recv()) {
            self.append_play_output(publication.log);
        }
        let quiet = self.quiet_stop;
        if let Ok(Ok(logs)) = worker.worker.submit(move |game, worker_host| {
            game.quiet_stop = quiet;
            game.stop_play_now(worker_host);
            std::mem::take(&mut game.log)
        }).map(|reply| reply.recv()) {
            self.append_play_output(logs);
        }
    }
}
