//! Keep plugin work, a running playtest and Team Create going on the main
//! thread when the window stops receiving redraws (another workspace, minimized).
//! On macOS, App Nap can still delay event-loop wakeups while the app is hidden.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use eframe::{egui, App, CreationContext, EframeWinitApplication, NativeOptions, UserEvent};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::WindowId;

use crate::app::RustudioApp;

// Both eframe and the deadline callback access the app on the event-loop thread.
struct SharedApp(Rc<RefCell<RustudioApp>>);

impl App for SharedApp {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.borrow_mut().raw_input_hook(ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.0.borrow_mut().logic(ctx, frame);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.0.borrow_mut().ui(ui, frame);
    }

    fn on_exit(&mut self) {
        self.0.borrow_mut().on_exit();
    }
}

pub fn run(
    name: &str,
    mut options: NativeOptions,
    create: impl FnOnce(
        &CreationContext<'_>,
    ) -> Result<Box<RustudioApp>, Box<dyn std::error::Error + Send + Sync>>,
) -> eframe::Result {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    if let Some(hook) = options.event_loop_builder.take() {
        hook(&mut builder);
    }
    let event_loop = builder.build()?;
    // Bind our Wayland `wl_data_device` synchronously BEFORE `eframe::create_native`
    // spawns `smithay-clipboard`, so we are always the primary `wl_data_device`
    // (`m_vDevices[0]` on Hyprland) for file drag-and-drop.
    {
        use eframe::egui_wgpu::wgpu::rwh::{HasDisplayHandle, RawDisplayHandle};
        if let Ok(dh) = event_loop.display_handle() {
            if let RawDisplayHandle::Wayland(w) = dh.as_raw() {
                // SAFETY: winit's event loop display stays alive for the lifetime of the process.
                unsafe { crate::wayland_dnd::init_wayland_display(w.display.as_ptr()) };
            }
        }
    }
    // Mailbox doesn't hold frames back to the refresh: pace them ourselves,
    // except on Wayland where egui-wgpu calls window.pre_present_notify() every
    // frame and winit already holds RedrawRequested until the compositor's
    // wl_surface.frame callback (the exact display refresh). A second timer on
    // top of wl_surface.frame drifts past vblank and drops frames to half rate.
    let wayland = is_wayland(&event_loop);
    let pace_refresh = !wayland
        && !cfg!(any(target_os = "ios", target_os = "android"))
        && options.wgpu_options.surface.present_mode == eframe::egui_wgpu::wgpu::PresentMode::Mailbox;
    let app_handle = RefCell::new(None);
    let initialized = Cell::new(false);
    let eframe = eframe::create_native(
        name,
        options,
        Box::new(|cc| {
            let app = create(cc)?;
            initialized.set(true);
            let app = Rc::new(RefCell::new(*app));
            *app_handle.borrow_mut() = Some(Rc::downgrade(&app));
            Ok(Box::new(SharedApp(app)))
        }),
        &event_loop,
    );
    event_loop.run_app(&mut NativeLoop {
        eframe,
        app_handle: &app_handle,
        root_window: None,
        wheel_received: None,
        last_wheel: None,
        wayland,
        pace_refresh,
        refresh_mhz: None,
        pace_next: None,
        idle_since: None,
        redraw_wanted: None,
        modifiers: ModifiersState::empty(),
        suspended: false,
    })?;
    // create_native logs its initialization error before exiting the loop.
    // Preserve a failing exit status even though it only exposes winit's result.
    if !initialized.get() {
        return Err(eframe::Error::AppCreation(
            "eframe failed to initialize the editor".into(),
        ));
    }
    Ok(())
}

struct NativeLoop<'a> {
    eframe: EframeWinitApplication<'a>,
    app_handle: &'a RefCell<Option<Weak<RefCell<RustudioApp>>>>,
    root_window: Option<WindowId>,
    wheel_received: Option<Instant>,
    last_wheel: Option<Instant>,
    /// True on Wayland, where `wl_surface.frame` already paces redraws to the
    /// display's refresh rate.
    wayland: bool,
    /// Mailbox presentation on platforms without compositor frame callbacks
    /// (X11, Windows, macOS): an Unlimited frame limit means the display's
    /// refresh rate, as Studio's own frame cap does, so the GPU never runs
    /// unbounded (FIFO did this pacing by blocking the main thread).
    pace_refresh: bool,
    /// (when read, mHz): the fastest connected display, re-read every 2 s.
    refresh_mhz: Option<(Instant, u32)>,
    /// Phase-locked next redraw deadline for software frame pacing (explicit
    /// 60/30 FPS cap, or Mailbox on non-Wayland platforms).
    pace_next: Option<Instant>,
    /// When the loop last went idle (--bench sleep accounting).
    idle_since: Option<Instant>,
    /// The earliest root redraw asked for and not yet drawn (hidden-window
    /// detection: app.rs tick_between_frames).
    redraw_wanted: Option<Instant>,
    /// Current keyboard modifiers, used to detect raw OS paste shortcuts
    /// (`Ctrl+V` / `Cmd+V` / `Ctrl+Shift+V`) before `egui-winit` drops them
    /// when the clipboard holds only custom binary MIME data.
    modifiers: ModifiersState,
    /// True between `suspended()` and `resumed()`. On iOS, submitting Metal
    /// command buffers while backgrounded terminates the app immediately.
    suspended: bool,
}

/// Whether an iOS `KeyEvent` represents the virtual/hardware Return key
/// delivered as a character or text string (`\n`, `\r`, `\r\n`, or Apple's
/// ETX `\u{3}`).
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
fn is_ios_return_key(logical_key: &Key, text: Option<&str>) -> bool {
    let is_return_str = |s: &str| matches!(s, "\n" | "\r" | "\r\n" | "\u{3}");
    let logical_return = matches!(logical_key, Key::Character(c) if is_return_str(c.as_str()));
    let text_return = text.is_some_and(is_return_str);
    logical_return || text_return
}

/// winit 0.30's iOS `WinitView::handle_insert_text` turns the software
/// keyboard's Return key into `Key::Character("\n")` with `text: Some("\n")`,
/// which `egui-winit` drops as a non-printable control character. Map `\n`, `\r`,
/// `\r\n`, and Apple's ETX (`\u{3}`) to `NamedKey::Enter` so Return submits
/// chat, modals, and newlines.
#[cfg_attr(not(target_os = "ios"), allow(dead_code))]
fn normalize_ios_key_event(mut event: WindowEvent) -> WindowEvent {
    if let WindowEvent::KeyboardInput { event: ref mut key_ev, .. } = event {
        if is_ios_return_key(&key_ev.logical_key, key_ev.text.as_deref()) {
            key_ev.logical_key = Key::Named(NamedKey::Enter);
            key_ev.physical_key = PhysicalKey::Code(KeyCode::Enter);
            key_ev.text = None;
        }
    }
    event
}

/// How long an asked-for redraw may stay undrawn before the window counts as hidden.
const HIDDEN_AFTER: Duration = Duration::from_millis(250);

impl ApplicationHandler<UserEvent> for NativeLoop<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.suspended = false;
        self.pace_next = None;
        self.refresh_mhz = None;
        self.idle_since = None;
        self.redraw_wanted = None;
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            rustudio_account::quick_login::set_app_suspended(false);
            rustudio_core::android_telemetry::reset_perf_window();
            rustudio_core::android_telemetry::push("lifecycle", "resumed");
            #[cfg(target_os = "android")]
            rustudio_core::android_ffi::refresh_window_metrics();
        }
        self.eframe.resumed(event_loop);
        if let Some(app) = self.app_handle.borrow().as_ref().and_then(Weak::upgrade) {
            if let Ok(mut app) = app.try_borrow_mut() {
                app.on_resumed();
            }
        }
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        // Wait for any in-flight background 3D render submission before eframe
        // destroys the native window surface (prevents Android/iOS GPU races).
        rustudio_render::render_thread::wait();
        self.suspended = true;
        self.pace_next = None;
        self.root_window = None;
        self.wheel_received = None;
        self.last_wheel = None;
        self.redraw_wanted = None;
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            rustudio_account::quick_login::set_app_suspended(true);
            if let Some(app) = self.app_handle.borrow().as_ref().and_then(Weak::upgrade) {
                if let Ok(mut app) = app.try_borrow_mut() {
                    app.ed.app_suspended = true;
                    app.ed.app_suspended_at = Some(rustudio_core::time::Instant::now());
                    app.ed.autosave_on_suspend();
                }
            }
        }
        rustudio_core::rustudio_settings::flush();
        crate::plugin_host::widgets_ui::on_exit();
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            // On Android always trim caches on suspend; on iOS only trim on
            // low-RAM devices (<= 3 GB, e.g. iPhone 8/X/XR) or when under OS
            // memory pressure so 4 GB+ iPhones keep instant resume without
            // re-uploading textures.
            let should_trim = cfg!(target_os = "android")
                || rustudio_core::platform::ios_is_low_ram()
                || rustudio_core::platform::low_memory();
            if should_trim {
                if let Some(app) = self.app_handle.borrow().as_ref().and_then(Weak::upgrade) {
                    if let Ok(mut app) = app.try_borrow_mut() {
                        app.ed.game.assets.trim_memory();
                        app.ed.game.textures.evict_all_loose();
                    }
                }
                rustudio_core::assets::clear_mesh_triangles_cache();
                rustudio_core::mesh_bvh::clear_cache();
                rustudio_physics::physics::clear_caches();
                rustudio_engine::gui::clear_measured_cache();
                rustudio_engine::bytecode_cache::clear_memory();
                rustudio_core::core_scripts::clear_cache();
                rustudio_engine::runtime::domains::media::clear_pcm_cache();
                rustudio_core::heap::trim();
            }
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            rustudio_core::android_telemetry::push("lifecycle", "suspended");
            rustudio_core::android_telemetry::flush_now();
        }
        self.eframe.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.eframe.exiting(event_loop);
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        // --bench: how long the loop slept, and how much of that was a
        // deadline it set itself (the frame limit) rather than events.
        if let Some(at) = self.idle_since.take() {
            let ms = at.elapsed().as_secs_f64() * 1000.0;
            rustudio_core::bench::add(
                if matches!(cause, StartCause::ResumeTimeReached { .. }) { "loop_sleep_deadline" } else { "loop_sleep_events" },
                ms,
                1,
            );
        }
        self.eframe.new_events(event_loop, cause);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        #[cfg(target_os = "ios")]
        let event = normalize_ios_key_event(event);
        match &event {
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::Focused(true) => crate::os_clipboard::invalidate_probe_cache(),
            WindowEvent::KeyboardInput { event: key_ev, is_synthetic, .. }
                if !is_synthetic && key_ev.state == ElementState::Pressed =>
            {
                let command = if cfg!(any(target_os = "macos", target_os = "ios")) {
                    self.modifiers.super_key()
                } else {
                    self.modifiers.control_key()
                };
                let is_v = matches!(&key_ev.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
                    || matches!(key_ev.physical_key, PhysicalKey::Code(KeyCode::KeyV));
                let is_paste = matches!(key_ev.logical_key, Key::Named(NamedKey::Paste))
                    || (command && !self.modifiers.alt_key() && is_v)
                    || (cfg!(target_os = "windows")
                        && self.modifiers.shift_key()
                        && matches!(key_ev.logical_key, Key::Named(NamedKey::Insert)));
                if is_paste {
                    crate::os_clipboard::note_paste_key(self.modifiers.shift_key());
                }
            }
            _ => {}
        }
        let redraw = matches!(event, WindowEvent::RedrawRequested);
        if cfg!(any(target_os = "ios", target_os = "android")) && self.suspended && redraw {
            return;
        }
        if redraw && self.root_window.is_none() {
            self.root_window = Some(id);
        }
        let root = self.root_window == Some(id);
        let wheel = root && matches!(event, WindowEvent::MouseWheel { .. });
        let trace_wheel = wheel && wheel_trace_enabled();
        let received = wheel.then(Instant::now);
        if trace_wheel {
            self.wheel_received = received;
        }
        // Wayland can defer request_redraw until a compositor callback.
        // Submit isolated wheel input now. Frequent wheel events use winit's
        // normal coalescing, and Play retains its simulation cadence.
        let idle_wheel = cfg!(target_os = "linux") && received.is_some_and(|now| {
            let isolated = self.last_wheel.replace(now).is_none_or(|last| now - last >= Duration::from_millis(60));
            isolated && self.app_handle.borrow().as_ref().and_then(Weak::upgrade).is_some_and(|app| {
                !app.borrow().ed.game.is_playing()
            })
        });
        if root && redraw {
            self.pace_next = self
                .pace_period(event_loop)
                .map(|period| next_paced_deadline(self.pace_next, Instant::now(), period));
            // The display frame starts with the redraw (UI, paint, present);
            // app.rs leaves the boundary to this loop when it runs.
            NATIVE_FRAMES.store(true, std::sync::atomic::Ordering::Relaxed);
            rustudio_core::profiler::frame(rustudio_core::profiler::FrameKind::Render);
        }
        let _redraw = rustudio_core::bench::scope(if redraw { "native_redraw" } else { "loop_window_event" });
        self.eframe.window_event(event_loop, id, event);
        if idle_wheel && !event_loop.exiting() {
            self.eframe.window_event(event_loop, id, WindowEvent::RedrawRequested);
        }
        if root && (redraw || idle_wheel) {
            if let Some(received) = self.wheel_received.take() {
                eprintln!("[wheel] window event to present return {:.2} ms (immediate {idle_wheel})",
                    received.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        let _s = rustudio_core::bench::scope("loop_device_event");
        self.eframe.device_event(event_loop, id, event);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, mut event: UserEvent) {
        let _s = rustudio_core::bench::scope("loop_user_event");
        #[allow(irrefutable_let_patterns)]
        if cfg!(any(target_os = "ios", target_os = "android"))
            && self.suspended
            && matches!(event, UserEvent::RequestRepaint { .. })
        {
            return;
        }
        // Schedule requested frames without sleeping in the UI thread. Winit
        // window input and resize can still trigger an immediate redraw.
        #[allow(irrefutable_let_patterns)]
        if let UserEvent::RequestRepaint { viewport_id, when, .. } = &mut event {
            if *viewport_id == egui::ViewportId::ROOT {
                if let Some(period) = self.pace_period(event_loop) {
                    let now = Instant::now();
                    let floor = self
                        .pace_next
                        .map(|due| due.min(now + period))
                        .or_else(|| self.last_ui_frame().map(|last| last + period));
                    if let Some(floor) = floor {
                        *when = (*when).max(floor);
                    }
                }
            }
        }
        #[allow(irrefutable_let_patterns)]
        if let UserEvent::RequestRepaint { viewport_id, when, .. } = &event {
            if *viewport_id == egui::ViewportId::ROOT {
                let served = |w: Instant| self.last_ui_frame().is_some_and(|l| l >= w);
                self.redraw_wanted = match self.redraw_wanted {
                    Some(w) if !served(w) => Some(w.min(*when)),
                    _ => Some(*when),
                };
            }
        }
        self.eframe.user_event(event_loop, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if cfg!(any(target_os = "ios", target_os = "android")) && self.suspended {
            // While Android is backgrounded (ANativeWindow surface destroyed),
            // never call eframe/wgpu redraws, but keep CPU-only Team Create,
            // Playtest, and plugin ticks alive at a gentle cadence while our
            // foreground KeepAliveService holds the process out of the freezer.
            #[cfg(target_os = "android")]
            if let Some(app) = self.app_handle.borrow().as_ref().and_then(Weak::upgrade) {
                if let Ok(mut app) = app.try_borrow_mut() {
                    let now = Instant::now();
                    if let Some(deadline) = app.tick_between_frames(now, true) {
                        let min_floor = if app.ed.mcp.has_urgent_work() {
                            Duration::from_millis(25)
                        } else {
                            Duration::from_millis(100)
                        };
                        event_loop.set_control_flow(ControlFlow::WaitUntil(deadline.max(now + min_floor)));
                        return;
                    }
                }
            }
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        let s = rustudio_core::bench::scope("loop_about_to_wait");
        self.eframe.about_to_wait(event_loop);
        if event_loop.exiting() {
            return;
        }
        drop(s);
        self.idle_since = Some(Instant::now());
        let _s = rustudio_core::bench::scope("loop_plugins_idle");
        // A redraw dispatched in this iteration has already ticked plugins.
        // If the compositor paused redraws, work from the deadline directly.
        let Some(app) = self.app_handle.borrow().as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let now = Instant::now();
        // A redraw asked for that hasn't come: the compositor stopped
        // drawing the window (Wayland sends hidden surfaces no frame callbacks).
        let hidden = self.redraw_wanted.is_some_and(|w| {
            now >= w + HIDDEN_AFTER && app.borrow().last_ui_frame.is_none_or(|l| l < w)
        });
        let deadline = app.borrow_mut().tick_between_frames(now, hidden);
        // (checks again once the stall is long enough to count as hidden)
        let deadline = match self.redraw_wanted.filter(|_| !hidden) {
            Some(w) if app.borrow().last_ui_frame.is_none_or(|l| l < w) => {
                Some(deadline.map_or(w + HIDDEN_AFTER, |d| d.min(w + HIDDEN_AFTER)))
            }
            _ => deadline,
        };
        if let Some(deadline) = deadline {
            event_loop.set_control_flow(with_plugin_deadline(event_loop.control_flow(), deadline));
        }
    }
}

impl NativeLoop<'_> {
    fn pace_period(&mut self, event_loop: &ActiveEventLoop) -> Option<Duration> {
        let cap_mhz = rustudio_core::rustudio_settings::fps_limit().map_or(0, |f| (f * 1000.0).round() as u32);
        let mhz = if cap_mhz > 0 {
            let refresh = if self.wayland { self.refresh_mhz(event_loop) } else { 0 };
            effective_cap_mhz(self.wayland, cap_mhz, refresh)?
        } else if self.pace_refresh && eframe::egui_wgpu::winit::root_surface_uses_mailbox() {
            self.refresh_mhz(event_loop)
        } else {
            return None;
        };
        Some(frame_period(mhz))
    }

    fn refresh_mhz(&mut self, event_loop: &ActiveEventLoop) -> u32 {
        if let Some((at, mhz)) = self.refresh_mhz {
            if at.elapsed() < Duration::from_secs(2) {
                return mhz;
            }
        }
        let mhz = refresh_cap_mhz(event_loop.available_monitors().filter_map(|m| m.refresh_rate_millihertz()));
        self.refresh_mhz = Some((Instant::now(), mhz));
        mhz
    }

    fn last_ui_frame(&self) -> Option<Instant> {
        self.app_handle.borrow().as_ref().and_then(Weak::upgrade).and_then(|app| app.borrow().last_ui_frame)
    }
}

fn is_wayland(event_loop: &EventLoop<UserEvent>) -> bool {
    #[cfg(target_os = "linux")]
    {
        use winit::platform::wayland::EventLoopExtWayland;
        event_loop.is_wayland()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = event_loop;
        false
    }
}

/// On Wayland, `wl_surface.frame` already paces frames to the display's refresh
/// rate; an explicit FPS cap at or above the refresh rate (within 1 Hz, e.g.
/// 144 FPS on a 143.912 Hz panel) skips the redundant software timer so it
/// cannot beat against vblank and halve the frame rate.
fn effective_cap_mhz(wayland: bool, cap_mhz: u32, refresh_mhz: u32) -> Option<u32> {
    if wayland && refresh_mhz > 0 && cap_mhz.saturating_add(1_000) >= refresh_mhz {
        return None;
    }
    Some(cap_mhz)
}

/// The redraw cap for mailbox presentation on non-Wayland platforms: the
/// fastest display's refresh rate in millihertz (a window can move to it),
/// 60 Hz when none reports one.
fn refresh_cap_mhz(millihertz: impl Iterator<Item = u32>) -> u32 {
    millihertz.filter(|m| *m >= 24_000).max().unwrap_or(60_000)
}

fn frame_period(millihertz: u32) -> Duration {
    Duration::from_nanos(1_000_000_000_000u64 / u64::from(millihertz.max(1)))
}

/// Phase-locked frame deadline so timer wakeup slack doesn't accumulate across
/// frames, while re-anchoring after an idle gap, early input redraw, or overrun
/// so no catch-up burst runs.
fn next_paced_deadline(prev: Option<Instant>, now: Instant, period: Duration) -> Instant {
    match prev {
        Some(due) if now >= due && now.saturating_duration_since(due) < period => due + period,
        _ => now + period,
    }
}

fn wheel_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RUSTUDIO_INPUT_TRACE").is_some())
}

fn with_plugin_deadline(flow: ControlFlow, deadline: Instant) -> ControlFlow {
    match flow {
        ControlFlow::Wait => ControlFlow::WaitUntil(deadline),
        ControlFlow::WaitUntil(repaint) => ControlFlow::WaitUntil(deadline.min(repaint)),
        ControlFlow::Poll => ControlFlow::Poll,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_skips_software_timer_when_fps_cap_matches_refresh() {
        assert_eq!(effective_cap_mhz(true, 144_000, 143_912), None);
        assert_eq!(effective_cap_mhz(true, 144_000, 144_001), None);
        assert_eq!(effective_cap_mhz(true, 240_000, 143_912), None);
        assert_eq!(effective_cap_mhz(true, 60_000, 143_912), Some(60_000));
        assert_eq!(effective_cap_mhz(false, 144_000, 143_912), Some(144_000));
    }

    #[test]
    fn mailbox_redraws_are_capped_at_the_fastest_display() {
        assert_eq!(refresh_cap_mhz([59_951, 143_998].into_iter()), 143_998);
        assert_eq!(refresh_cap_mhz(std::iter::empty()), 60_000);
        assert_eq!(refresh_cap_mhz([0].into_iter()), 60_000);
        assert_eq!(frame_period(144_000), Duration::from_nanos(6_944_444));
        assert_eq!(frame_period(143_912), Duration::from_nanos(6_948_690));
    }

    #[test]
    fn paced_deadline_keeps_grid_without_catchup_burst() {
        let t0 = Instant::now();
        let period = frame_period(144_000);
        let d1 = next_paced_deadline(None, t0, period);
        assert_eq!(d1, t0 + period);
        // Slightly late wakeup stays on the grid instead of drifting forward.
        let d2 = next_paced_deadline(Some(d1), d1 + Duration::from_micros(300), period);
        assert_eq!(d2, t0 + period * 2);
        // Idle gap (> 1 period late) re-anchors instead of bursting.
        let after_idle = d2 + period * 3;
        assert_eq!(next_paced_deadline(Some(d2), after_idle, period), after_idle + period);
        // Early input-driven redraw re-anchors forward from now.
        let early = d2 - Duration::from_millis(2);
        assert_eq!(next_paced_deadline(Some(d2), early, period), early + period);
    }

    #[test]
    fn plugin_deadline_wakes_a_sleeping_event_loop_without_delaying_redraws() {
        let now = Instant::now();
        let deadline = now + Duration::from_millis(100);
        let later = deadline + Duration::from_millis(1);
        assert_eq!(
            with_plugin_deadline(ControlFlow::Wait, deadline),
            ControlFlow::WaitUntil(deadline)
        );
        assert_eq!(
            with_plugin_deadline(ControlFlow::WaitUntil(later), deadline),
            ControlFlow::WaitUntil(deadline)
        );
        assert_eq!(
            with_plugin_deadline(ControlFlow::WaitUntil(now), deadline),
            ControlFlow::WaitUntil(now)
        );
        assert_eq!(
            with_plugin_deadline(ControlFlow::Poll, deadline),
            ControlFlow::Poll
        );
    }

    #[test]
    fn normalize_ios_key_event_maps_return_variants_to_enter() {
        use winit::keyboard::NativeKey;
        for ch in ["\n", "\r", "\r\n", "\u{3}"] {
            assert!(
                is_ios_return_key(&Key::Character(ch.into()), Some(ch)),
                "ch={ch:?} must normalize to Enter"
            );
            assert!(
                is_ios_return_key(&Key::Unidentified(NativeKey::Unidentified), Some(ch)),
                "unidentified key with text={ch:?} must normalize to Enter"
            );
        }
        assert!(!is_ios_return_key(&Key::Character("a".into()), Some("a")));
        assert!(!is_ios_return_key(&Key::Named(NamedKey::Space), Some(" ")));
    }
}

/// Set once the windowed loop marks the display frames itself.
pub static NATIVE_FRAMES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
