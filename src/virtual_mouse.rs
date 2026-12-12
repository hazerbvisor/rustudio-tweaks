//! Unified cross-platform virtual cursor engine & draggable on-screen Virtual
//! Mouse touchpad overlay.
//!
//! Works identically across Android, iOS, Web, and Desktop mobile preview:
//! - Maintains a single [`VirtualMouseState`] shared by both the on-screen
//!   [`VirtualMousePad`] touchpad, iOS pointer and Android API 26+ hardware capture.
//! - Drains queued relative deltas, button transitions, and scroll events into
//!   `egui::RawInput::events` on the **same frame** inside `App::raw_input_hook`
//!   so the 3D viewport, gizmos, plugins, Playtest, and all egui UI consume the
//!   virtual cursor uniformly as standard pointer events.
//! - Registers [`VirtualCursorPlugin`] once per `egui::Context` to paint the
//!   crisp vector arrow cursor on [`egui::Order::Debug`] (above `Order::Tooltip`
//!   overlays) and sync `cursor_hidden` from `ViewportCommand::CursorVisible`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, Event, FontId, Id, Modifiers, MouseWheelUnit, Order,
    PointerButton, Pos2, Rect, Shape, Stroke, StrokeKind, TouchId, TouchPhase, Vec2,
};
use rustudio_core::rustudio_settings::{self as rs, VirtualMouseLayout};
use rustudio_core::time::Instant;
use rustudio_engine::theme;

use crate::android_bridge::{self, HapticKind};

pub const VM_VIEWPORT_ZONES_KEY: &str = "rustudio_vm_viewport_zones";
pub const VM_CLIENT_ZONES_KEY: &str = "rustudio_vm_client_zones";

pub const PAD_WIDTH: f32 = 224.0;
pub const PAD_HEIGHT: f32 = 176.0;
pub const MIN_PAD_SIZE: Vec2 = Vec2::new(168.0, 132.0);
pub const MAX_PAD_SIZE: Vec2 = Vec2::new(1200.0, 900.0);
const RESIZE_HIT_SIZE: f32 = 22.0;
const PAD_MARGIN: f32 = 8.0;
const GRIP_HEIGHT: f32 = 26.0;
const BTN_ROW_HEIGHT: f32 = 36.0;
const INNER_PAD: f32 = 6.0;
pub const PILL_SIZE: Vec2 = Vec2::new(34.0, 34.0);

const TAP_MAX_DURATION: Duration = Duration::from_millis(260);
const TAP_MAX_TRAVEL_PT: f32 = 10.0;
const DOUBLE_TAP_MAX_GAP: Duration = Duration::from_millis(320);
const DOUBLE_TAP_MAX_DIST_PT: f32 = 26.0;
const TWO_FINGER_TAP_MAX_DURATION: Duration = Duration::from_millis(280);
const TWO_FINGER_TAP_MAX_TRAVEL_PT: f32 = 12.0;
const SCROLL_DEADZONE_PT: f32 = 4.0;
const SCROLL_POINTS_PER_LINE: f32 = 22.0;

// Android MotionEvent action & button bitmask constants shared with
// `RustudioActivity.java` and `VirtualMousePad`.
pub const ACTION_DOWN: i32 = 0;
pub const ACTION_UP: i32 = 1;
pub const ACTION_MOVE: i32 = 2;
pub const ACTION_CANCEL: i32 = 3;
pub const ACTION_HOVER_MOVE: i32 = 7;
pub const ACTION_SCROLL: i32 = 8;
pub const ACTION_HOVER_EXIT: i32 = 10;
pub const ACTION_BUTTON_PRESS: i32 = 11;
pub const ACTION_BUTTON_RELEASE: i32 = 12;
pub const BUTTON_PRIMARY: i32 = 1;
pub const BUTTON_SECONDARY: i32 = 2;
pub const BUTTON_TERTIARY: i32 = 4;

/// Reserved synthetic touch ID used by the single-pointer desktop mouse fallback
/// when interacting with the Virtual Mouse touchpad on desktop preview/simulator.
const MOUSE_FALLBACK_TOUCH_ID: TouchId = TouchId(u64::MAX - 1);

// ---------------------------------------------------------------------------
// Unified Same-Frame Virtual Cursor Engine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum VirtualMouseOp {
    HardwareMouseDetected(bool),
    PointerCaptureChanged(bool),
    SoftVirtualMouse(bool),
    MouseCapture {
        action: i32,
        dx: f32,
        dy: f32,
        button_state: i32,
        action_button: i32,
        scroll_x: f32,
        scroll_y: f32,
        abs_x: f32,
        abs_y: f32,
        is_captured: bool,
        is_soft: bool,
    },
}

struct VirtualMouseState {
    pos: Pos2,
    drag_pos: Pos2,
    initialized: bool,
    buttons: i32,
    active: bool,
    is_captured: bool,
    soft_active: bool,
    locked_look: bool,
    cursor_hidden: bool,
    right_press_pos: Option<Pos2>,
}

impl VirtualMouseState {
    // An uncaptured hardware mouse already has a native cursor, even on
    // the first frame before the on-screen touchpad has auto-hidden.
    fn draws_cursor(&self) -> bool {
        self.initialized && if self.active { self.is_captured } else { self.soft_active }
    }

    const fn new() -> Self {
        Self {
            pos: Pos2::ZERO,
            drag_pos: Pos2::ZERO,
            initialized: false,
            buttons: 0,
            active: false,
            is_captured: false,
            soft_active: false,
            locked_look: false,
            cursor_hidden: false,
            right_press_pos: None,
        }
    }
}

static VIRTUAL_MOUSE: Mutex<VirtualMouseState> = Mutex::new(VirtualMouseState::new());
static QUEUE: Mutex<Vec<VirtualMouseOp>> = Mutex::new(Vec::new());

struct VirtualCursorPlugin;

impl egui::Plugin for VirtualCursorPlugin {
    fn debug_name(&self) -> &'static str {
        "rustudio_virtual_cursor"
    }

    fn on_end_pass(&mut self, ui: &mut egui::Ui) {
        paint_virtual_cursor(ui.ctx());
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut egui::FullOutput) {
        // winit 0.30 cannot grab or warp on iOS. Translate both Locked and
        // Confined requests, including those from embedded Playtest clients.
        #[cfg(target_os = "ios")]
        for vp in output.viewport_output.values_mut() {
            vp.commands.retain(|cmd| match cmd {
                egui::ViewportCommand::CursorGrab(mode) => {
                    rustudio_core::ios_ffi::set_mouse_lock(!matches!(mode, egui::viewport::CursorGrab::None));
                    false
                }
                egui::ViewportCommand::CursorPosition(_) => false,
                _ => true,
            });
        }
        for vp in output.viewport_output.values() {
            for cmd in &vp.commands {
                if let egui::ViewportCommand::CursorVisible(visible) = cmd {
                    VIRTUAL_MOUSE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .cursor_hidden = !*visible;
                }
            }
        }
    }
}

/// Returns true when `pos` lies inside an unobstructed 3D viewport (either the
/// main 3D viewport published under [`VM_VIEWPORT_ZONES_KEY`] or an in-app
/// `PlayClient` viewport registered under [`VM_CLIENT_ZONES_KEY`], with no open
/// modal/popup or covering egui overlay layer).
pub fn is_over_unobstructed_viewport(ctx: &egui::Context, pos: Pos2) -> bool {
    if ctx.memory(|m| m.top_modal_layer()).is_some()
        || egui::Popup::is_any_open(ctx)
        || ctx.data(|d| d.get_temp::<bool>(Id::new("rustudio_modal_open")).unwrap_or(false))
    {
        return false;
    }
    let layer = ctx.layer_id_at(pos);
    let over_client = ctx.data(|d| {
        d.get_temp::<Vec<(Rect, egui::LayerId)>>(Id::new(VM_CLIENT_ZONES_KEY))
            .is_some_and(|zones| {
                zones
                    .iter()
                    .any(|(r, l)| r.is_positive() && r.contains(pos) && layer == Some(*l))
            })
    });
    if over_client {
        return true;
    }
    if layer.is_some_and(|l| l.order != Order::Background) {
        return false;
    }
    let Some((vp_rect, blocked)) = ctx.data(|d| {
        d.get_temp::<(Rect, Vec<Rect>)>(Id::new(VM_VIEWPORT_ZONES_KEY))
    }) else {
        return true;
    };
    if !vp_rect.is_positive() || !vp_rect.contains(pos) {
        return false;
    }
    !blocked.iter().any(|r| r.contains(pos))
}

/// Paints the crisp vector arrow cursor on [`Order::Debug`] (above all UI,
/// including `Order::Tooltip` overlays like the virtual mouse pad, virtual
/// keyboard, menus, and popups) when active, initialized, and not hidden/locked.
pub fn paint_virtual_cursor(ctx: &egui::Context) {
    let (active, hidden, pos) = {
        let vm = VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
        (
            vm.draws_cursor(),
            vm.locked_look || vm.cursor_hidden,
            vm.pos,
        )
    };
    if !active || hidden {
        return;
    }
    if ctx.output(|o| o.cursor_icon == egui::CursorIcon::None) {
        return;
    }
    let layer = egui::LayerId::new(Order::Debug, Id::new("rustudio_virtual_cursor"));
    let painter = ctx.layer_painter(layer);
    let p0 = pos;
    let p1 = pos + Vec2::new(0.0, 17.0);
    let p2 = pos + Vec2::new(4.2, 13.0);
    let p3 = pos + Vec2::new(7.0, 19.0);
    let p4 = pos + Vec2::new(9.6, 17.8);
    let p5 = pos + Vec2::new(6.8, 12.0);
    let p6 = pos + Vec2::new(12.2, 12.0);
    let fill = Color32::WHITE;
    painter.add(Shape::convex_polygon(vec![p0, p1, p2], fill, Stroke::NONE));
    painter.add(Shape::convex_polygon(vec![p0, p2, p5], fill, Stroke::NONE));
    painter.add(Shape::convex_polygon(vec![p0, p5, p6], fill, Stroke::NONE));
    painter.add(Shape::convex_polygon(vec![p2, p3, p4, p5], fill, Stroke::NONE));
    painter.add(Shape::closed_line(
        vec![p0, p1, p2, p3, p4, p5, p6],
        Stroke::new(1.5, Color32::from_rgb(15, 15, 20)),
    ));
}

fn push_op(op: VirtualMouseOp) {
    if let Ok(mut q) = QUEUE.lock() {
        // Coalesce consecutive pure-motion ACTION_MOVE / ACTION_HOVER_MOVE
        // packets with matching button/capture/soft state and zero scroll so
        // high-polling mice never flood egui.
        let coalesced = match (&op, q.last_mut()) {
            (
                VirtualMouseOp::MouseCapture {
                    action: a_new,
                    button_state: b_new,
                    action_button: 0,
                    dx: dx_new,
                    dy: dy_new,
                    scroll_x: sx_new,
                    scroll_y: sy_new,
                    abs_x: ax_new,
                    abs_y: ay_new,
                    is_captured: cap_new,
                    is_soft: soft_new,
                },
                Some(VirtualMouseOp::MouseCapture {
                    action: a_old,
                    button_state: b_old,
                    action_button: 0,
                    dx: dx_old,
                    dy: dy_old,
                    scroll_x: sx_old,
                    scroll_y: sy_old,
                    abs_x: ax_old,
                    abs_y: ay_old,
                    is_captured: cap_old,
                    is_soft: soft_old,
                }),
            ) if matches!(*a_new, ACTION_MOVE | ACTION_HOVER_MOVE)
                && *a_old == *a_new
                && *b_old == *b_new
                && *cap_old == *cap_new
                && *soft_old == *soft_new
                && *sx_new == 0.0
                && *sy_new == 0.0
                && *sx_old == 0.0
                && *sy_old == 0.0 =>
            {
                *dx_old += *dx_new;
                *dy_old += *dy_new;
                *ax_old = *ax_new;
                *ay_old = *ay_new;
                true
            }
            _ => false,
        };
        if !coalesced {
            q.push(op);
        }
    }
}

/// Updates virtual cursor visibility from `Game::cursor_cmd` / `mouse_lock`.
pub fn set_cursor_hidden(hidden: bool) {
    VIRTUAL_MOUSE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cursor_hidden = hidden;
}

/// Called from Android JNI `RustudioActivity.nativeHardwareMouseDetected` when
/// a hardware mouse is detected or real finger touch resumes touch mode.
pub fn on_hardware_mouse_detected(active: bool) {
    push_op(VirtualMouseOp::HardwareMouseDetected(active));
}

/// Called from Android JNI `RustudioActivity.nativePointerCaptureChanged` when
/// Android grants or revokes pointer capture.
pub fn on_pointer_capture_changed(has_capture: bool) {
    push_op(VirtualMouseOp::PointerCaptureChanged(has_capture));
}

/// Called from Android JNI `RustudioActivity.nativeMouseCapture` (API 26+
/// `OnCapturedPointerListener` and uncaptured fallback).
#[allow(clippy::too_many_arguments)]
pub fn on_mouse_capture(
    action: i32,
    dx: f32,
    dy: f32,
    button_state: i32,
    action_button: i32,
    scroll_x: f32,
    scroll_y: f32,
    abs_x: f32,
    abs_y: f32,
    is_captured: bool,
) {
    push_op(VirtualMouseOp::MouseCapture {
        action,
        dx,
        dy,
        button_state,
        action_button,
        scroll_x,
        scroll_y,
        abs_x,
        abs_y,
        is_captured,
        is_soft: false,
    });
}

/// NativeMouse.Packet in IosBridge.swift. UIKit owns the visible pointer, so
/// even a locked relative packet must not enable the synthetic Android cursor.
/// Negative positions mean "keep the current anchor"; the queue coalesces
/// adjacent motion but never across a button transition.
#[cfg(any(target_os = "ios", test))]
pub(crate) extern "C" fn on_ios_mouse(kind: i32, buttons: i32, x: f32, y: f32, dx: f32, dy: f32) {
    if ![x, y, dx, dy].iter().all(|v| v.is_finite()) {
        return;
    }
    let buttons = buttons & (BUTTON_PRIMARY | BUTTON_SECONDARY | BUTTON_TERTIARY);
    match kind {
        0 if x >= 0.0 && y >= 0.0 => {
            on_mouse_capture(ACTION_MOVE, dx, dy, buttons, 0, 0.0, 0.0, x, y, false);
        }
        1 => {
            on_mouse_capture(ACTION_MOVE, dx, dy, buttons, 0, 0.0, 0.0, -1.0, -1.0, false);
        }
        2 => {
            on_mouse_capture(ACTION_SCROLL, 0.0, 0.0, buttons, 0, dx, dy, x, y, false);
        }
        3 | 4 => {
            if kind == 3 {
                // Release before PointerGone, including when the soft pad is
                // also enabled. A handoff (4) already has a new touch position.
                on_mouse_capture(ACTION_CANCEL, 0.0, 0.0, 0, 0, 0.0, 0.0, -1.0, -1.0, false);
                on_mouse_capture(ACTION_HOVER_EXIT, 0.0, 0.0, 0, 0, 0.0, 0.0, -1.0, -1.0, false);
            }
            on_hardware_mouse_detected(false);
        }
        _ => {}
    }
}

/// Enables or disables the on-screen soft virtual mouse cursor without
/// affecting physical hardware mouse capture state.
pub fn set_soft_virtual_mouse(active: bool) {
    push_op(VirtualMouseOp::SoftVirtualMouse(active));
}

/// Injects a soft virtual touchpad packet into the unified `MouseCapture`
/// pipeline without tripping physical hardware mouse state.
pub fn on_soft_mouse_capture(
    action: i32,
    dx: f32,
    dy: f32,
    button_state: i32,
    action_button: i32,
    scroll_x: f32,
    scroll_y: f32,
) {
    push_op(VirtualMouseOp::MouseCapture {
        action,
        dx,
        dy,
        button_state,
        action_button,
        scroll_x,
        scroll_y,
        abs_x: -1.0,
        abs_y: -1.0,
        is_captured: true,
        is_soft: true,
    });
}

/// Returns true while a physical hardware mouse is active in [`VirtualMouseState`].
pub fn is_physical_mouse_active() -> bool {
    VIRTUAL_MOUSE.lock().map(|vm| vm.active).unwrap_or(false)
}

/// Returns true while either the soft on-screen virtual mouse or a captured
/// physical hardware mouse is active.
pub fn is_virtual_mouse_active() -> bool {
    VIRTUAL_MOUSE
        .lock()
        .map(|vm| (vm.active && vm.is_captured) || vm.soft_active)
        .unwrap_or(false)
}

/// Returns the current virtual cursor position in logical points, if active & initialized.
pub fn cursor_pos() -> Option<Pos2> {
    let vm = VIRTUAL_MOUSE.lock().ok()?;
    vm.draws_cursor().then_some(vm.pos)
}

/// Returns true while RMB viewport orbit lock is holding the virtual cursor.
pub fn is_locked_look() -> bool {
    VIRTUAL_MOUSE.lock().map(|vm| vm.locked_look).unwrap_or(false)
}

/// Returns true while the virtual cursor is currently hidden by `CursorVisible(false)`.
pub fn is_cursor_hidden() -> bool {
    VIRTUAL_MOUSE
        .lock()
        .map(|vm| vm.cursor_hidden)
        .unwrap_or(false)
}

/// Installs [`VirtualCursorPlugin`] once per `egui::Context` and drains all
/// queued virtual mouse operations into `raw.events` on the **same frame**.
pub fn before_frame(ctx: &egui::Context, raw: &mut egui::RawInput) {
    rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
    rustudio_engine::mouse_lock::install_cursor_visible(|visible| set_cursor_hidden(!visible));

    let plugin_flag = Id::new("rustudio_vc_plugin_installed");
    let need_plugin = ctx.data_mut(|d| {
        if d.get_temp::<bool>(plugin_flag).unwrap_or(false) {
            false
        } else {
            d.insert_temp(plugin_flag, true);
            true
        }
    });
    if need_plugin {
        ctx.add_plugin(VirtualCursorPlugin);
    }

    let screen_rect = raw.screen_rect.unwrap_or_else(|| ctx.content_rect());
    if screen_rect.is_positive() {
        if let Ok(mut vm) = VIRTUAL_MOUSE.lock() {
            if !vm.initialized {
                vm.pos = screen_rect.center();
                vm.drag_pos = vm.pos;
                vm.initialized = true;
            } else {
                vm.pos.x = vm.pos.x.clamp(screen_rect.min.x, screen_rect.max.x);
                vm.pos.y = vm.pos.y.clamp(screen_rect.min.y, screen_rect.max.y);
                vm.drag_pos.x = vm.drag_pos.x.clamp(screen_rect.min.x, screen_rect.max.x);
                vm.drag_pos.y = vm.drag_pos.y.clamp(screen_rect.min.y, screen_rect.max.y);
            }
        }
    }

    let ops = {
        let Ok(mut q) = QUEUE.lock() else {
            return;
        };
        std::mem::take(&mut *q)
    };

    // Determine whether Android hardware pointer capture is already active or
    // becoming active on this frame. While captured (or transitioning into
    // capture), drop any stale uncaptured winit pointer events (`PointerMoved`,
    // `PointerButton`, `PointerGone` — including `ACTION_CANCEL` button-ups
    // emitted by Android when `requestPointerCapture()` steals the stream) so
    // they cannot abort an in-progress RMB camera drag or jump the cursor.
    let mut in_or_entering_capture = VIRTUAL_MOUSE
        .lock()
        .map(|vm| vm.is_captured)
        .unwrap_or(false);
    for op in &ops {
        match op {
            VirtualMouseOp::PointerCaptureChanged(cap) => in_or_entering_capture = *cap,
            VirtualMouseOp::HardwareMouseDetected(false) => in_or_entering_capture = false,
            _ => {}
        }
    }

    // Keep uncaptured OS/winit mouse position and button state mirrored into
    // `VIRTUAL_MOUSE` so engaging Android pointer capture mid-RMB-drag never
    // teleports the cursor to a stale position (e.g. pre-rotation center /
    // bottom-left) or injects duplicate button presses (#156).
    let has_touch = raw.events.iter().any(|e| matches!(e, Event::Touch { .. }));
    if !has_touch && in_or_entering_capture {
        raw.events.retain(|e| {
            !matches!(
                e,
                Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone
            )
        });
    } else if !has_touch {
        if let Ok(mut vm) = VIRTUAL_MOUSE.lock() {
            if !vm.is_captured && (!vm.soft_active || vm.active) {
                for ev in &raw.events {
                    match ev {
                        Event::PointerMoved(p) => {
                            let mut pos = *p;
                            if screen_rect.is_positive() {
                                pos.x = pos.x.clamp(screen_rect.min.x, screen_rect.max.x);
                                pos.y = pos.y.clamp(screen_rect.min.y, screen_rect.max.y);
                            }
                            vm.pos = pos;
                            vm.drag_pos = pos;
                            vm.initialized = true;
                            #[cfg(target_os = "android")]
                            {
                                vm.active = true;
                            }
                        }
                        Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            ..
                        } => {
                            let mut p = *pos;
                            if screen_rect.is_positive() {
                                p.x = p.x.clamp(screen_rect.min.x, screen_rect.max.x);
                                p.y = p.y.clamp(screen_rect.min.y, screen_rect.max.y);
                            }
                            vm.pos = p;
                            vm.drag_pos = p;
                            vm.initialized = true;
                            let mask = match button {
                                PointerButton::Primary => BUTTON_PRIMARY,
                                PointerButton::Secondary => BUTTON_SECONDARY,
                                PointerButton::Middle => BUTTON_TERTIARY,
                                _ => 0,
                            };
                            if mask != 0 {
                                if *pressed {
                                    vm.buttons |= mask;
                                    if mask == BUTTON_SECONDARY {
                                        let can_lock = is_over_unobstructed_viewport(ctx, p);
                                        vm.right_press_pos = can_lock.then_some(p);
                                        vm.locked_look = can_lock;
                                    }
                                } else {
                                    vm.buttons &= !mask;
                                    if mask == BUTTON_SECONDARY {
                                        vm.right_press_pos = None;
                                        vm.locked_look = false;
                                    }
                                }
                            }
                            #[cfg(target_os = "android")]
                            {
                                vm.active = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    if ops.is_empty() {
        sync_mouse_lock_active();
        return;
    }

    let current_modifiers = ctx.input(|i| i.modifiers);
    for op in ops {
        match op {
            VirtualMouseOp::HardwareMouseDetected(active) => {
                let mut vm = VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
                let was_active = vm.active;
                vm.active = active;
                if !active {
                    vm.is_captured = false;
                    #[cfg(target_os = "android")]
                    winit::platform::android::set_pointer_capture_active(false);
                    if was_active && !vm.soft_active {
                        let prev_buttons = vm.buttons;
                        let release_pos = vm.drag_pos;
                        vm.buttons = 0;
                        vm.locked_look = false;
                        vm.right_press_pos = None;
                        release_held_buttons(raw, prev_buttons, release_pos, current_modifiers);
                    }
                }
            }
            VirtualMouseOp::PointerCaptureChanged(has_capture) => {
                let mut vm = VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
                let was_captured = vm.is_captured;
                vm.is_captured = has_capture;
                #[cfg(target_os = "android")]
                if !has_capture {
                    winit::platform::android::set_pointer_capture_active(false);
                }
                if !has_capture && was_captured {
                    let prev_buttons = vm.buttons;
                    let release_pos = vm.drag_pos;
                    vm.buttons = 0;
                    vm.locked_look = false;
                    let anchor = vm.right_press_pos.take();
                    release_held_buttons(raw, prev_buttons, release_pos, current_modifiers);
                    if let Some(a) = anchor {
                        vm.pos = a;
                        vm.drag_pos = a;
                        raw.events.push(Event::PointerMoved(a));
                    }
                }
            }
            VirtualMouseOp::SoftVirtualMouse(active) => {
                let mut vm = VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
                let was_soft = vm.soft_active;
                vm.soft_active = active;
                if active && !was_soft {
                    if !vm.initialized && screen_rect.is_positive() {
                        vm.pos = screen_rect.center();
                        vm.drag_pos = vm.pos;
                        vm.initialized = true;
                    }
                    if vm.initialized {
                        raw.events.push(Event::PointerMoved(vm.pos));
                    }
                } else if !active && was_soft && !vm.active {
                    let prev_buttons = vm.buttons;
                    let release_pos = vm.drag_pos;
                    vm.buttons = 0;
                    vm.locked_look = false;
                    let anchor = vm.right_press_pos.take();
                    release_held_buttons(raw, prev_buttons, release_pos, current_modifiers);
                    if let Some(a) = anchor {
                        vm.pos = a;
                        vm.drag_pos = a;
                        raw.events.push(Event::PointerMoved(a));
                    }
                }
            }
            VirtualMouseOp::MouseCapture {
                action,
                dx,
                dy,
                button_state,
                action_button,
                scroll_x,
                scroll_y,
                abs_x,
                abs_y,
                is_captured,
                is_soft,
            } => {
                let ppp = ctx.pixels_per_point().max(0.5);
                // Virtual UI cursor moves in logical points (`dx / ppp`), while 3D
                // camera look (`Event::MouseMoved`) uses raw unscaled pixels matching
                // desktop `egui-winit`.
                let ui_delta = Vec2::new(dx / ppp, dy / ppp);
                let raw_delta = Vec2::new(dx, dy);
                let mut vm = VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
                if is_soft {
                    vm.soft_active = true;
                } else {
                    vm.active = true;
                    vm.is_captured = is_captured;
                }
                if !vm.initialized && screen_rect.is_positive() {
                    vm.pos = if !is_captured && abs_x >= 0.0 && abs_y >= 0.0 {
                        Pos2::new(abs_x / ppp, abs_y / ppp)
                    } else {
                        screen_rect.center()
                    };
                    vm.drag_pos = vm.pos;
                    vm.initialized = true;
                    raw.events.push(Event::PointerMoved(vm.pos));
                }

                if !is_captured && action == ACTION_HOVER_EXIT {
                    raw.events.push(Event::PointerGone);
                    continue;
                }

                let mut new_buttons = button_state;
                if action == ACTION_BUTTON_PRESS && action_button != 0 {
                    new_buttons |= action_button;
                } else if action == ACTION_BUTTON_RELEASE && action_button != 0 {
                    new_buttons &= !action_button;
                } else if !is_captured && action == ACTION_DOWN && button_state == 0 && action_button == 0 {
                    new_buttons |= BUTTON_PRIMARY;
                } else if !is_captured && action == ACTION_UP && button_state == 0 && action_button == 0 {
                    new_buttons &= !BUTTON_PRIMARY;
                } else if action == ACTION_CANCEL {
                    new_buttons = 0;
                }

                let right_held = (new_buttons & BUTTON_SECONDARY) != 0
                    && (vm.buttons & BUTTON_SECONDARY) != 0;
                let lock_pos = right_held && vm.locked_look;

                if !is_captured && abs_x >= 0.0 && abs_y >= 0.0 {
                    let mut target = Pos2::new(abs_x / ppp, abs_y / ppp);
                    if screen_rect.is_positive() {
                        target.x = target.x.clamp(screen_rect.min.x, screen_rect.max.x);
                        target.y = target.y.clamp(screen_rect.min.y, screen_rect.max.y);
                    }
                    if raw_delta.x != 0.0 || raw_delta.y != 0.0 {
                        raw.events.push(Event::MouseMoved(raw_delta));
                    }
                    if !lock_pos
                        && !vm.cursor_hidden
                        && (target != vm.pos || ui_delta.x != 0.0 || ui_delta.y != 0.0)
                    {
                        vm.pos = target;
                        vm.drag_pos = vm.pos;
                        raw.events.push(Event::PointerMoved(vm.pos));
                    }
                } else if raw_delta.x != 0.0 || raw_delta.y != 0.0 {
                    raw.events.push(Event::MouseMoved(raw_delta));
                    if !lock_pos && !vm.cursor_hidden {
                        vm.pos += ui_delta;
                        if screen_rect.is_positive() {
                            vm.pos.x = vm.pos.x.clamp(screen_rect.min.x, screen_rect.max.x);
                            vm.pos.y = vm.pos.y.clamp(screen_rect.min.y, screen_rect.max.y);
                        }
                        vm.drag_pos = vm.pos;
                        raw.events.push(Event::PointerMoved(vm.pos));
                    }
                }

                let prev_buttons = vm.buttons;
                if new_buttons != prev_buttons {
                    for (mask, button) in [
                        (BUTTON_PRIMARY, PointerButton::Primary),
                        (BUTTON_SECONDARY, PointerButton::Secondary),
                        (BUTTON_TERTIARY, PointerButton::Middle),
                    ] {
                        let was = (prev_buttons & mask) != 0;
                        let now = (new_buttons & mask) != 0;
                        if was != now {
                            if mask == BUTTON_SECONDARY && !now {
                                if let Some(anchor) = vm.right_press_pos.take() {
                                    vm.pos = anchor;
                                }
                                vm.drag_pos = vm.pos;
                                vm.locked_look = false;
                                raw.events.push(Event::PointerMoved(vm.pos));
                                raw.events.push(Event::PointerButton {
                                    pos: vm.pos,
                                    button,
                                    pressed: false,
                                    modifiers: current_modifiers,
                                });
                                rustudio_engine::mouse_lock::push_virtual_mouse_frame_button(
                                    vm.pos,
                                    pointer_button_id(button),
                                    false,
                                );
                                continue;
                            }
                            if mask == BUTTON_SECONDARY && now {
                                let can_lock = is_over_unobstructed_viewport(ctx, vm.pos);
                                vm.right_press_pos = can_lock.then_some(vm.pos);
                                vm.drag_pos = vm.pos;
                                vm.locked_look = can_lock;
                            }
                            let event_pos = vm.pos;
                            raw.events.push(Event::PointerMoved(event_pos));
                            raw.events.push(Event::PointerButton {
                                pos: event_pos,
                                button,
                                pressed: now,
                                modifiers: current_modifiers,
                            });
                            rustudio_engine::mouse_lock::push_virtual_mouse_frame_button(
                                event_pos,
                                pointer_button_id(button),
                                now,
                            );
                        }
                    }
                    vm.buttons = new_buttons;
                }

                if (action == ACTION_SCROLL || scroll_x != 0.0 || scroll_y != 0.0)
                    && (scroll_x != 0.0 || scroll_y != 0.0)
                {
                    raw.events.push(Event::MouseWheel {
                        unit: MouseWheelUnit::Line,
                        delta: Vec2::new(scroll_x, scroll_y),
                        phase: TouchPhase::Move,
                        modifiers: current_modifiers,
                    });
                }
            }
        }
    }

    sync_mouse_lock_active();
    ctx.request_repaint();
}

fn sync_mouse_lock_active() {
    rustudio_engine::mouse_lock::set_virtual_mouse_active(
        is_virtual_mouse_active() || is_physical_mouse_active(),
    );
}

fn pointer_button_id(button: PointerButton) -> u8 {
    match button {
        PointerButton::Primary => 1,
        PointerButton::Secondary => 2,
        PointerButton::Middle => 3,
        _ => 0,
    }
}

fn release_held_buttons(
    raw: &mut egui::RawInput,
    prev_buttons: i32,
    release_pos: Pos2,
    modifiers: Modifiers,
) {
    for (mask, button) in [
        (BUTTON_PRIMARY, PointerButton::Primary),
        (BUTTON_SECONDARY, PointerButton::Secondary),
        (BUTTON_TERTIARY, PointerButton::Middle),
    ] {
        if (prev_buttons & mask) != 0 {
            raw.events.push(Event::PointerButton {
                pos: release_pos,
                button,
                pressed: false,
                modifiers,
            });
            rustudio_engine::mouse_lock::push_virtual_mouse_frame_button(
                release_pos,
                pointer_button_id(button),
                false,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Virtual Mouse Touchpad Overlay UI & Gestures
// ---------------------------------------------------------------------------

fn apply_opacity(c: Color32, opacity: f32) -> Color32 {
    let a = ((c.a() as f32) * opacity).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn with_opacity(c: Color32, base_alpha: u8, opacity: f32) -> Color32 {
    let a = ((base_alpha as f32) * (c.a() as f32 / 255.0) * opacity)
        .round()
        .clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PadButton {
    Lmb,
    Lock,
    Rmb,
    Mmb,
}

#[derive(Clone, Copy, Debug)]
enum PadTouchRole {
    Grip { grab_offset: Vec2 },
    Resize { start_pos: Pos2, start_size: Vec2 },
    HideBtn,
    Trackpad {
        last: Pos2,
        since: Instant,
        travel: f32,
        multi: bool,
    },
    Button(PadButton),
}

#[derive(Clone, Copy, Debug)]
struct MultiTapState {
    started: Instant,
    max_fingers: usize,
    max_travel: f32,
    scrolled: bool,
}

/// Draggable, resizable on-screen touchpad that drives the unified virtual cursor.
pub struct VirtualMousePad {
    /// Persisted top-left position of the expanded pad (clamped to safe area).
    pub pos: Option<Pos2>,
    /// Persisted size of the expanded pad (clamped to `[MIN_PAD_SIZE, MAX_PAD_SIZE]` and safe area).
    pub size: Option<Vec2>,
    /// When collapsed, renders as a tiny edge-docked restore pill and hides the cursor.
    pub collapsed: bool,
    /// Latched LMB drag-lock state.
    drag_lock: bool,
    /// Currently held soft button mask (`BUTTON_PRIMARY | BUTTON_SECONDARY | BUTTON_TERTIARY`).
    held_buttons: i32,
    lmb_touches: BTreeSet<TouchId>,
    rmb_touches: BTreeSet<TouchId>,
    mmb_touches: BTreeSet<TouchId>,
    pad_touches: BTreeMap<TouchId, PadTouchRole>,
    /// Active touch currently pressing the collapsed edge-docked restore pill.
    pill_touch: Option<TouchId>,
    /// Touch-tolerant pointer press memory for the collapsed restore pill Area.
    pill_pressed: bool,
    /// True while single-pointer desktop mouse fallback is dragging/pressing inside the pad/pill.
    mouse_fallback_active: bool,
    mouse_fallback_last_pos: Pos2,
    /// Frames remaining after `pad_touches` / `pill_touch` empties to keep stripping
    /// delayed synthetic pointer events from `egui-winit` when no non-pad touch is active.
    pad_touch_cooldown: u8,
    /// Last completed single-finger tap `(time, pos)` for double-tap-and-hold drag.
    last_tap: Option<(Instant, Pos2)>,
    /// Active double-tap-and-hold touch keeping `BUTTON_PRIMARY` held while moving.
    tap_drag_touch: Option<TouchId>,
    /// Active multi-finger trackpad gesture state for two-finger tap = RMB.
    multi_tap: Option<MultiTapState>,
    /// Whether `set_soft_virtual_mouse(true)` is currently active.
    soft_cursor_on: bool,
    /// Last UI mode (`mobile_ui()`) this pad's layout was loaded for, so Mobile
    /// UI and Desktop UI maintain independent pad placement/size/collapse state.
    mode_mobile: bool,
    /// Cached rects from the last rendered frame (logical points).
    pad_rect: Option<Rect>,
    grip_rect: Rect,
    hide_rect: Rect,
    resize_rect: Rect,
    trackpad_rect: Rect,
    lmb_rect: Rect,
    lock_rect: Rect,
    rmb_rect: Rect,
    mmb_rect: Rect,
    pill_rect: Option<Rect>,
}

impl Default for VirtualMousePad {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualMousePad {
    pub fn new() -> Self {
        let mode_mobile = rs::mobile_ui();
        #[cfg(not(test))]
        let layout = rs::virtual_mouse_layout_for(mode_mobile);
        #[cfg(test)]
        let layout = VirtualMouseLayout::default();
        let mut s = Self::from_layout(layout);
        s.mode_mobile = mode_mobile;
        s
    }

    pub fn from_layout(layout: VirtualMouseLayout) -> Self {
        let layout = layout.sanitized();
        Self {
            pos: layout.pos.map(|p| Pos2::new(p[0], p[1])),
            size: layout.size.map(|s| Vec2::new(s[0], s[1])),
            collapsed: layout.collapsed,
            drag_lock: false,
            held_buttons: 0,
            lmb_touches: BTreeSet::new(),
            rmb_touches: BTreeSet::new(),
            mmb_touches: BTreeSet::new(),
            pad_touches: BTreeMap::new(),
            pill_touch: None,
            pill_pressed: false,
            mouse_fallback_active: false,
            mouse_fallback_last_pos: Pos2::ZERO,
            pad_touch_cooldown: 0,
            last_tap: None,
            tap_drag_touch: None,
            multi_tap: None,
            soft_cursor_on: false,
            mode_mobile: rs::mobile_ui(),
            pad_rect: None,
            grip_rect: Rect::NOTHING,
            hide_rect: Rect::NOTHING,
            resize_rect: Rect::NOTHING,
            trackpad_rect: Rect::NOTHING,
            lmb_rect: Rect::NOTHING,
            lock_rect: Rect::NOTHING,
            rmb_rect: Rect::NOTHING,
            mmb_rect: Rect::NOTHING,
            pill_rect: None,
        }
    }

    /// Switches the loaded touchpad geometry/collapse state when toggling
    /// between Mobile UI and Desktop UI so each mode keeps its own layout.
    pub fn sync_mode(&mut self, mobile_ui: bool) {
        if self.mode_mobile == mobile_ui {
            return;
        }
        self.mode_mobile = mobile_ui;
        #[cfg(not(test))]
        {
            let layout = rs::virtual_mouse_layout_for(mobile_ui).sanitized();
            self.pos = layout.pos.map(|p| Pos2::new(p[0], p[1]));
            self.size = layout.size.map(|s| Vec2::new(s[0], s[1]));
            self.collapsed = layout.collapsed;
        }
    }

    pub fn to_layout(&self) -> VirtualMouseLayout {
        VirtualMouseLayout {
            pos: self.pos.map(|p| [p.x, p.y]),
            size: self.size.map(|s| [s.x, s.y]),
            collapsed: self.collapsed,
        }
    }

    fn persist_layout(&self) {
        #[cfg(not(test))]
        rs::set_virtual_mouse_layout_for(self.mode_mobile, &self.to_layout());
    }

    /// True if any finger or mouse fallback press is currently active on the pad or pill.
    pub fn has_active_touch(&self) -> bool {
        !self.pad_touches.is_empty() || self.pill_touch.is_some() || self.mouse_fallback_active
    }

    /// True if `id` is currently owned by the virtual mouse pad or restore pill.
    pub fn is_touch_owned(&self, id: TouchId) -> bool {
        self.pad_touches.contains_key(&id) || self.pill_touch == Some(id)
    }

    /// Clears LMB drag-lock if active (e.g. Android Back button). Returns true if cleared.
    pub fn clear_drag_lock(&mut self) -> bool {
        if self.drag_lock {
            self.drag_lock = false;
            self.sync_buttons();
            true
        } else {
            false
        }
    }

    /// Returns true if the virtual mouse feature should currently be visible
    /// (enabled in settings and not auto-hidden by soft keyboard or physical mouse).
    pub fn is_visible(&self, kb_open: bool) -> bool {
        if !rs::virtual_mouse_enabled() {
            return false;
        }
        if kb_open {
            return false;
        }
        if rs::virtual_mouse_auto_hide() && is_physical_mouse_active() {
            return false;
        }
        true
    }

    /// Last rendered rect of the expanded virtual mouse touchpad, if visible.
    pub fn pad_rect(&self) -> Option<Rect> {
        self.pad_rect
    }

    /// Last rendered rect of the collapsed edge-docked restore pill, if visible.
    pub fn pill_rect(&self) -> Option<Rect> {
        self.pill_rect
    }

    /// Active on-screen rect of the virtual mouse overlay (expanded pad or collapsed pill).
    pub fn active_rect(&self) -> Option<Rect> {
        self.pad_rect.or(self.pill_rect)
    }

    fn effective_buttons(&self) -> i32 {
        let mut mask = 0;
        if self.drag_lock || !self.lmb_touches.is_empty() || self.tap_drag_touch.is_some() {
            mask |= BUTTON_PRIMARY;
        }
        if !self.rmb_touches.is_empty() {
            mask |= BUTTON_SECONDARY;
        }
        if !self.mmb_touches.is_empty() {
            mask |= BUTTON_TERTIARY;
        }
        mask
    }

    fn sync_buttons(&mut self) {
        let next = self.effective_buttons();
        if next == self.held_buttons {
            return;
        }
        let prev = self.held_buttons;
        self.held_buttons = next;
        for bit in [BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY] {
            let was = (prev & bit) != 0;
            let now = (next & bit) != 0;
            if was != now {
                let action = if now {
                    ACTION_BUTTON_PRESS
                } else {
                    ACTION_BUTTON_RELEASE
                };
                on_soft_mouse_capture(action, 0.0, 0.0, next, bit, 0.0, 0.0);
            }
        }
    }

    fn release_all(&mut self) {
        self.pad_touches.clear();
        self.pill_touch = None;
        self.pill_pressed = false;
        self.mouse_fallback_active = false;
        self.pad_touch_cooldown = 0;
        self.lmb_touches.clear();
        self.rmb_touches.clear();
        self.mmb_touches.clear();
        self.tap_drag_touch = None;
        self.last_tap = None;
        self.multi_tap = None;
        self.drag_lock = false;
        self.sync_buttons();
    }

    fn sync_soft_cursor(&mut self, active: bool) -> bool {
        if self.soft_cursor_on != active {
            self.soft_cursor_on = active;
            set_soft_virtual_mouse(active);
            true
        } else {
            false
        }
    }

    fn classify_touch(&self, pos: Pos2, pad_rect: Rect) -> PadTouchRole {
        if self.hide_rect.expand(4.0).contains(pos) {
            PadTouchRole::HideBtn
        } else if self.resize_rect.contains(pos) {
            PadTouchRole::Resize {
                start_pos: pos,
                start_size: pad_rect.size(),
            }
        } else if self.grip_rect.contains(pos) {
            PadTouchRole::Grip {
                grab_offset: pos - pad_rect.min,
            }
        } else if self.lmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Lmb)
        } else if self.lock_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Lock)
        } else if self.rmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Rmb)
        } else if self.mmb_rect.contains(pos) {
            PadTouchRole::Button(PadButton::Mmb)
        } else {
            PadTouchRole::Trackpad {
                last: pos,
                since: Instant::now(),
                travel: 0.0,
                multi: false,
            }
        }
    }

    fn active_trackpad_count(&self) -> usize {
        self.pad_touches
            .values()
            .filter(|r| matches!(r, PadTouchRole::Trackpad { .. }))
            .count()
    }

    /// Intercepts `Event::Touch` sequences (and desktop single-pointer mouse
    /// fallback when no raw `Event::Touch` events exist) starting inside the
    /// expanded pad or collapsed restore pill BEFORE `touch_scroll.process`
    /// and normal egui dispatch, stripping paired synthetic pointer events with
    /// a 2-frame cooldown and queuing soft mouse ops drained on the same frame
    /// by [`before_frame`].
    pub fn process_touches(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        kb_open: bool,
    ) {
        if !self.is_visible(kb_open) {
            if !self.pad_touches.is_empty()
                || self.pill_touch.is_some()
                || self.mouse_fallback_active
                || self.held_buttons != 0
                || self.drag_lock
                || self.tap_drag_touch.is_some()
            {
                self.release_all();
            }
            self.sync_soft_cursor(false);
            return;
        }

        let has_raw_touch_event = raw
            .events
            .iter()
            .any(|e| matches!(e, Event::Touch { .. }));
        if has_raw_touch_event && self.mouse_fallback_active {
            // Real touch arrived; cancel desktop mouse fallback cleanly.
            self.mouse_fallback_active = false;
            self.pad_touches.remove(&MOUSE_FALLBACK_TOUCH_ID);
            if self.pill_touch == Some(MOUSE_FALLBACK_TOUCH_ID) {
                self.pill_touch = None;
            }
            self.lmb_touches.remove(&MOUSE_FALLBACK_TOUCH_ID);
            self.rmb_touches.remove(&MOUSE_FALLBACK_TOUCH_ID);
            self.mmb_touches.remove(&MOUSE_FALLBACK_TOUCH_ID);
            if self.tap_drag_touch == Some(MOUSE_FALLBACK_TOUCH_ID) {
                self.tap_drag_touch = None;
            }
            self.sync_buttons();
        }

        if self.collapsed {
            if !self.pad_touches.is_empty()
                || self.held_buttons != 0
                || self.drag_lock
                || self.tap_drag_touch.is_some()
            {
                let cooldown = self.pad_touch_cooldown;
                self.release_all();
                self.pad_touch_cooldown = cooldown;
            }
            let pill_rect = self.pill_rect;
            let mut had_pill_touch = false;
            let mut had_other_touch = false;
            let mut expand_requested = false;
            let mut focus_lost = false;
            let allow_mouse_fallback = !has_raw_touch_event
                && self.pill_touch.is_none()
                && self.pad_touch_cooldown == 0;

            let mut kept: Vec<Event> = Vec::with_capacity(raw.events.len());
            for ev in raw.events.drain(..) {
                match ev {
                    Event::WindowFocused(false) => {
                        focus_lost = true;
                        kept.push(ev);
                    }
                    Event::Touch { id, phase, pos, .. } => {
                        let belongs = match phase {
                            TouchPhase::Start => pill_rect.is_some_and(|r| r.expand(4.0).contains(pos)),
                            _ => self.pill_touch == Some(id),
                        };
                        if belongs {
                            had_pill_touch = true;
                            match phase {
                                TouchPhase::Start => {
                                    self.pill_touch = Some(id);
                                }
                                TouchPhase::Move => {}
                                TouchPhase::End => {
                                    self.pill_touch = None;
                                    if pill_rect.is_some_and(|r| r.expand(12.0).contains(pos)) {
                                        expand_requested = true;
                                    }
                                }
                                TouchPhase::Cancel => {
                                    self.pill_touch = None;
                                }
                            }
                        } else {
                            had_other_touch = true;
                            kept.push(ev);
                        }
                    }
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        ..
                    } if allow_mouse_fallback
                        && !self.mouse_fallback_active
                        && pill_rect.is_some_and(|r| r.expand(4.0).contains(pos)) =>
                    {
                        self.mouse_fallback_active = true;
                        self.mouse_fallback_last_pos = pos;
                    }
                    Event::PointerMoved(pos) if self.mouse_fallback_active => {
                        self.mouse_fallback_last_pos = pos;
                    }
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        ..
                    } if self.mouse_fallback_active => {
                        self.mouse_fallback_active = false;
                        if pill_rect.is_some_and(|r| r.expand(12.0).contains(pos)) {
                            expand_requested = true;
                        }
                    }
                    Event::PointerGone if self.mouse_fallback_active => {
                        self.mouse_fallback_active = false;
                    }
                    other => kept.push(other),
                }
            }

            let active_pill_touch = had_pill_touch || self.pill_touch.is_some();
            let strip_synthetic = if had_other_touch {
                self.pad_touch_cooldown = 0;
                false
            } else if active_pill_touch {
                self.pad_touch_cooldown = 2;
                true
            } else if self.pad_touch_cooldown > 0 {
                self.pad_touch_cooldown -= 1;
                true
            } else {
                false
            };
            if strip_synthetic {
                kept.retain(|e| {
                    !matches!(
                        e,
                        Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone
                    )
                });
            }
            raw.events = kept;

            if focus_lost {
                self.pill_touch = None;
                self.pill_pressed = false;
                self.mouse_fallback_active = false;
                self.sync_soft_cursor(false);
                return;
            }
            if expand_requested {
                self.collapsed = false;
                self.pill_pressed = false;
                self.mouse_fallback_active = false;
                self.persist_layout();
                android_bridge::haptic(HapticKind::Tick);
                self.sync_soft_cursor(true);
                ctx.request_repaint();
            } else {
                self.sync_soft_cursor(false);
            }
            return;
        }

        self.pill_touch = None;
        self.pill_pressed = false;
        self.sync_soft_cursor(true);
        let Some(pad_rect) = self.pad_rect else {
            return;
        };

        let mut had_pad_touch = false;
        let mut had_other_touch = false;
        let mut intercepted: Vec<(TouchId, TouchPhase, Pos2)> = Vec::new();
        let mut focus_lost = false;
        let allow_mouse_fallback = !has_raw_touch_event
            && self.pad_touches.is_empty()
            && self.pad_touch_cooldown == 0;

        // Pass 1: identify which touches (or desktop mouse fallback events) belong to the pad.
        let mut kept: Vec<Event> = Vec::with_capacity(raw.events.len());
        for ev in raw.events.drain(..) {
            match ev {
                Event::WindowFocused(false) => {
                    focus_lost = true;
                    kept.push(ev);
                }
                Event::Touch { id, phase, pos, .. } => {
                    let belongs = match phase {
                        TouchPhase::Start => pad_rect.contains(pos),
                        _ => self.pad_touches.contains_key(&id),
                    };
                    if belongs {
                        had_pad_touch = true;
                        intercepted.push((id, phase, pos));
                        if phase == TouchPhase::Start {
                            if self.pad_touches.remove(&id).is_some() {
                                self.lmb_touches.remove(&id);
                                self.rmb_touches.remove(&id);
                                self.mmb_touches.remove(&id);
                                if self.tap_drag_touch == Some(id) {
                                    self.tap_drag_touch = None;
                                }
                                self.sync_buttons();
                            }
                            let role = self.classify_touch(pos, pad_rect);
                            self.pad_touches.insert(id, role);
                        }
                    } else {
                        had_other_touch = true;
                        kept.push(ev);
                    }
                }
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    ..
                } if allow_mouse_fallback
                    && !self.mouse_fallback_active
                    && pad_rect.contains(pos) =>
                {
                    self.mouse_fallback_active = true;
                    self.mouse_fallback_last_pos = pos;
                    let role = self.classify_touch(pos, pad_rect);
                    self.pad_touches.insert(MOUSE_FALLBACK_TOUCH_ID, role);
                    intercepted.push((MOUSE_FALLBACK_TOUCH_ID, TouchPhase::Start, pos));
                }
                Event::PointerMoved(pos) if self.mouse_fallback_active => {
                    self.mouse_fallback_last_pos = pos;
                    intercepted.push((MOUSE_FALLBACK_TOUCH_ID, TouchPhase::Move, pos));
                }
                Event::PointerMoved(pos)
                    if allow_mouse_fallback
                        && !self.mouse_fallback_active
                        && pad_rect.contains(pos) =>
                {
                    // Keep the virtual cursor's hover position intact while the
                    // desktop pointer moves across the touchpad/button surface.
                    self.mouse_fallback_last_pos = pos;
                }
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    ..
                } if self.mouse_fallback_active => {
                    self.mouse_fallback_active = false;
                    self.mouse_fallback_last_pos = pos;
                    intercepted.push((MOUSE_FALLBACK_TOUCH_ID, TouchPhase::End, pos));
                }
                Event::PointerGone if self.mouse_fallback_active => {
                    self.mouse_fallback_active = false;
                    intercepted.push((
                        MOUSE_FALLBACK_TOUCH_ID,
                        TouchPhase::Cancel,
                        self.mouse_fallback_last_pos,
                    ));
                }
                other => kept.push(other),
            }
        }

        // Strip egui-winit's synthetic pointer events paired with pad touches when
        // no non-pad touch is present in this batch, including a 2-frame cooldown
        // after `pad_touches` empties to catch delayed synthetic finger-up events.
        let active_real_pad_touch = had_pad_touch
            || self
                .pad_touches
                .keys()
                .any(|&id| id != MOUSE_FALLBACK_TOUCH_ID);
        let strip_synthetic = if had_other_touch {
            self.pad_touch_cooldown = 0;
            false
        } else if active_real_pad_touch {
            self.pad_touch_cooldown = 2;
            true
        } else if self.pad_touch_cooldown > 0 {
            self.pad_touch_cooldown -= 1;
            true
        } else {
            false
        };
        if strip_synthetic {
            kept.retain(|e| {
                !matches!(
                    e,
                    Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone
                )
            });
        } else if active_real_pad_touch {
            if let Some(pad) = self.pad_rect {
                // Even when another finger is touching outside the pad, strip synthetic
                // pointer events whose coordinates fall inside the virtual touchpad so
                // RMB/LMB pad taps never leak as press_origin on the overlay.
                kept.retain(|e| match e {
                    Event::PointerMoved(p) => !pad.contains(*p),
                    Event::PointerButton { pos, .. } => !pad.contains(*pos),
                    _ => true,
                });
            }
        }
        raw.events = kept;

        if focus_lost {
            self.release_all();
            return;
        }
        if intercepted.is_empty() {
            return;
        }

        self.sync_soft_cursor(true);
        let ppp = ctx.pixels_per_point().max(0.5);
        let sens = rs::virtual_mouse_sensitivity();
        let tap_click_on = rs::virtual_mouse_tap_click();
        let double_tap_drag_on = rs::virtual_mouse_double_tap_drag();
        let two_finger_rmb_on = rs::virtual_mouse_two_finger_rmb();
        let natural_scroll = rs::virtual_mouse_natural_scroll();
        let scroll_speed = rs::virtual_mouse_scroll_speed();

        let mut move_dx = 0.0f32;
        let mut move_dy = 0.0f32;
        let mut scroll_dx = 0.0f32;
        let mut scroll_dy = 0.0f32;
        let mut tap_click = false;
        let mut two_finger_rmb = false;
        let mut collapse_requested = false;
        let mut layout_changed = false;

        for (id, phase, pos) in intercepted {
            match phase {
                TouchPhase::Start => {
                    if let Some(role) = self.pad_touches.get(&id).copied() {
                        match role {
                            PadTouchRole::Button(PadButton::Lmb) => {
                                self.lmb_touches.insert(id);
                                self.sync_buttons();
                                android_bridge::haptic(HapticKind::Tick);
                            }
                            PadTouchRole::Button(PadButton::Rmb) => {
                                self.rmb_touches.insert(id);
                                self.sync_buttons();
                                android_bridge::haptic(HapticKind::Tick);
                            }
                            PadTouchRole::Button(PadButton::Mmb) => {
                                self.mmb_touches.insert(id);
                                self.sync_buttons();
                                android_bridge::haptic(HapticKind::Tick);
                            }
                            PadTouchRole::Button(PadButton::Lock) => {
                                self.drag_lock = !self.drag_lock;
                                self.sync_buttons();
                                android_bridge::haptic(HapticKind::Tick);
                            }
                            PadTouchRole::Trackpad { .. } => {
                                let tp_count = self.active_trackpad_count();
                                if tp_count >= 2 {
                                    if self.tap_drag_touch.take().is_some() {
                                        self.sync_buttons();
                                    }
                                    self.last_tap = None;
                                    for r in self.pad_touches.values_mut() {
                                        if let PadTouchRole::Trackpad { multi, .. } = r {
                                            *multi = true;
                                        }
                                    }
                                    match &mut self.multi_tap {
                                        Some(mt) => mt.max_fingers = mt.max_fingers.max(tp_count),
                                        None => {
                                            self.multi_tap = Some(MultiTapState {
                                                started: Instant::now(),
                                                max_fingers: tp_count,
                                                max_travel: 0.0,
                                                scrolled: false,
                                            });
                                        }
                                    }
                                } else if double_tap_drag_on {
                                    if let Some((tap_time, tap_pos)) = self.last_tap {
                                        if tap_time.elapsed() <= DOUBLE_TAP_MAX_GAP
                                            && (pos - tap_pos).length() <= DOUBLE_TAP_MAX_DIST_PT
                                        {
                                            self.tap_drag_touch = Some(id);
                                            self.last_tap = None;
                                            self.sync_buttons();
                                            android_bridge::haptic(HapticKind::Tick);
                                        }
                                    }
                                }
                            }
                            PadTouchRole::Grip { .. }
                            | PadTouchRole::Resize { .. }
                            | PadTouchRole::HideBtn => {}
                        }
                    }
                }
                TouchPhase::Move => {
                    let tp_count = self.active_trackpad_count();
                    let mut updated_multi_travel: Option<f32> = None;
                    let mut allow_scroll = false;
                    if let Some(role) = self.pad_touches.get_mut(&id) {
                        match role {
                            PadTouchRole::Grip { grab_offset } => {
                                self.pos = Some(pos - *grab_offset);
                            }
                            PadTouchRole::Resize {
                                start_pos,
                                start_size,
                            } => {
                                let next = *start_size + (pos - *start_pos);
                                self.size = Some(Vec2::new(
                                    next.x.clamp(MIN_PAD_SIZE.x, MAX_PAD_SIZE.x),
                                    next.y.clamp(MIN_PAD_SIZE.y, MAX_PAD_SIZE.y),
                                ));
                            }
                            PadTouchRole::Trackpad {
                                last,
                                travel,
                                multi,
                                ..
                            } => {
                                let delta = pos - *last;
                                *last = pos;
                                *travel += delta.length();
                                if tp_count >= 2 {
                                    *multi = true;
                                    updated_multi_travel = Some(*travel);
                                    let already_scrolled =
                                        self.multi_tap.is_some_and(|mt| mt.scrolled);
                                    if already_scrolled || *travel > SCROLL_DEADZONE_PT {
                                        allow_scroll = true;
                                        let scale = 1.0 / (tp_count as f32);
                                        scroll_dx += delta.x * scale;
                                        scroll_dy += delta.y * scale;
                                    }
                                } else if !*multi {
                                    move_dx += delta.x;
                                    move_dy += delta.y;
                                }
                            }
                            PadTouchRole::HideBtn | PadTouchRole::Button(_) => {}
                        }
                    }
                    if let Some(t) = updated_multi_travel {
                        if let Some(mt) = self.multi_tap.as_mut() {
                            mt.max_travel = mt.max_travel.max(t);
                            if allow_scroll {
                                mt.scrolled = true;
                            }
                        }
                    }
                }
                TouchPhase::End | TouchPhase::Cancel => {
                    if let Some(role) = self.pad_touches.remove(&id) {
                        match role {
                            PadTouchRole::HideBtn => {
                                if phase == TouchPhase::End
                                    && self.hide_rect.expand(8.0).contains(pos)
                                {
                                    collapse_requested = true;
                                }
                            }
                            PadTouchRole::Button(PadButton::Lmb) => {
                                self.lmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Rmb) => {
                                self.rmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Button(PadButton::Mmb) => {
                                self.mmb_touches.remove(&id);
                                self.sync_buttons();
                            }
                            PadTouchRole::Trackpad {
                                since,
                                travel,
                                multi,
                                ..
                            } => {
                                if self.tap_drag_touch == Some(id) {
                                    self.tap_drag_touch = None;
                                    self.sync_buttons();
                                } else if !multi
                                    && phase == TouchPhase::End
                                    && travel <= TAP_MAX_TRAVEL_PT
                                    && since.elapsed() <= TAP_MAX_DURATION
                                {
                                    self.last_tap = Some((Instant::now(), pos));
                                    if tap_click_on {
                                        tap_click = true;
                                    }
                                }
                                if self.active_trackpad_count() == 0 {
                                    if let Some(mt) = self.multi_tap.take() {
                                        if phase == TouchPhase::End
                                            && two_finger_rmb_on
                                            && mt.max_fingers == 2
                                            && !mt.scrolled
                                            && mt.max_travel <= TWO_FINGER_TAP_MAX_TRAVEL_PT
                                            && mt.started.elapsed() <= TWO_FINGER_TAP_MAX_DURATION
                                        {
                                            two_finger_rmb = true;
                                        }
                                    }
                                }
                            }
                            PadTouchRole::Grip { .. } | PadTouchRole::Resize { .. } => {
                                layout_changed = true;
                            }
                            PadTouchRole::Button(PadButton::Lock) => {}
                        }
                    }
                }
            }
        }

        if collapse_requested {
            self.collapsed = true;
            self.release_all();
            // Keep stripping delayed synthetic finger-up events from the hide tap.
            self.pad_touch_cooldown = 2;
            self.persist_layout();
            android_bridge::haptic(HapticKind::Tick);
            self.sync_soft_cursor(false);
            ctx.request_repaint();
            return;
        }

        if layout_changed {
            self.persist_layout();
        }

        let btns = self.held_buttons;
        if move_dx != 0.0 || move_dy != 0.0 {
            on_soft_mouse_capture(
                ACTION_MOVE,
                move_dx * sens * ppp,
                move_dy * sens * ppp,
                btns,
                0,
                0.0,
                0.0,
            );
        }
        if scroll_dx != 0.0 || scroll_dy != 0.0 {
            let sign = if natural_scroll { -1.0 } else { 1.0 };
            let factor = scroll_speed * sign / SCROLL_POINTS_PER_LINE;
            on_soft_mouse_capture(
                ACTION_SCROLL,
                0.0,
                0.0,
                btns,
                0,
                scroll_dx * factor,
                scroll_dy * factor,
            );
        }
        if tap_click && (btns & BUTTON_PRIMARY) == 0 {
            on_soft_mouse_capture(
                ACTION_BUTTON_PRESS,
                0.0,
                0.0,
                btns | BUTTON_PRIMARY,
                BUTTON_PRIMARY,
                0.0,
                0.0,
            );
            on_soft_mouse_capture(
                ACTION_BUTTON_RELEASE,
                0.0,
                0.0,
                btns,
                BUTTON_PRIMARY,
                0.0,
                0.0,
            );
        }
        if two_finger_rmb && (btns & BUTTON_SECONDARY) == 0 {
            on_soft_mouse_capture(
                ACTION_BUTTON_PRESS,
                0.0,
                0.0,
                btns | BUTTON_SECONDARY,
                BUTTON_SECONDARY,
                0.0,
                0.0,
            );
            on_soft_mouse_capture(
                ACTION_BUTTON_RELEASE,
                0.0,
                0.0,
                btns,
                BUTTON_SECONDARY,
                0.0,
                0.0,
            );
        }
        ctx.request_repaint();
    }

    /// Renders the draggable touchpad (or collapsed edge-docked restore pill) on
    /// [`Order::Tooltip`] (above other UI overlays, below the [`Order::Debug`]
    /// virtual cursor).
    pub fn show(&mut self, ctx: &egui::Context, safe_rect: Rect, kb_open: bool) {
        self.show_with_pill_bounds(ctx, safe_rect, kb_open, safe_rect);
    }

    pub(crate) fn show_with_pill_bounds(&mut self, ctx: &egui::Context, safe_rect: Rect, kb_open: bool, pill_bounds: Rect) {
        self.sync_mode(rs::mobile_ui());
        if rs::take_virtual_mouse_reset() {
            self.pos = None;
            self.size = None;
            self.collapsed = false;
            self.persist_layout();
        }

        if !safe_rect.is_positive() || !self.is_visible(kb_open) {
            if !self.pad_touches.is_empty()
                || self.mouse_fallback_active
                || self.held_buttons != 0
                || self.drag_lock
                || self.tap_drag_touch.is_some()
            {
                self.release_all();
            }
            self.sync_soft_cursor(false);
            self.pad_rect = None;
            self.pill_rect = None;
            return;
        }

        // Inset inside display cutouts / notches so neither the pad nor the
        // edge-docked restore pill sits inside a cutout or back-swipe edge.
        let [raw_l, raw_t, raw_r, raw_b] = android_bridge::safe_insets_for(ctx);
        let win = ctx.viewport_rect();
        let inset_l = (win.min.x + raw_l - safe_rect.min.x).max(0.0);
        let inset_t = (win.min.y + raw_t - safe_rect.min.y).max(0.0);
        let inset_r = (safe_rect.max.x - (win.max.x - raw_r)).max(0.0);
        let inset_b = (safe_rect.max.y - (win.max.y - raw_b)).max(0.0);
        let inset_rect = Rect::from_min_max(
            Pos2::new(safe_rect.min.x + inset_l, safe_rect.min.y + inset_t),
            Pos2::new(
                (safe_rect.max.x - inset_r).max(safe_rect.min.x + inset_l + 1.0),
                (safe_rect.max.y - inset_b).max(safe_rect.min.y + inset_t + 1.0),
            ),
        );

        let opacity = rs::virtual_mouse_opacity();
        let avail_w = (inset_rect.width() - PAD_MARGIN * 2.0).max(120.0);
        let avail_h = (inset_rect.height() - PAD_MARGIN * 2.0).max(100.0);
        let max_w = avail_w.min(MAX_PAD_SIZE.x);
        let max_h = avail_h.min(MAX_PAD_SIZE.y);
        let min_w = MIN_PAD_SIZE.x.min(max_w);
        let min_h = MIN_PAD_SIZE.y.min(max_h);
        let desired = self.size.unwrap_or(Vec2::new(PAD_WIDTH, PAD_HEIGHT));
        let pad_size = Vec2::new(desired.x.clamp(min_w, max_w), desired.y.clamp(min_h, max_h));
        if self.size.is_some() {
            self.size = Some(pad_size);
        }

        let default_pos = Pos2::new(
            inset_rect.max.x - pad_size.x - PAD_MARGIN,
            inset_rect.max.y - pad_size.y - PAD_MARGIN,
        );
        let raw_pos = self.pos.unwrap_or(default_pos);
        let min_x = inset_rect.min.x + PAD_MARGIN;
        let max_x = (inset_rect.max.x - pad_size.x - PAD_MARGIN).max(min_x);
        let min_y = inset_rect.min.y + PAD_MARGIN;
        let max_y = (inset_rect.max.y - pad_size.y - PAD_MARGIN).max(min_y);
        let clamped_pos = Pos2::new(raw_pos.x.clamp(min_x, max_x), raw_pos.y.clamp(min_y, max_y));
        self.pos = Some(clamped_pos);

        if self.collapsed {
            self.sync_soft_cursor(false);
            self.pad_rect = None;

            let center_x = clamped_pos.x + pad_size.x * 0.5;
            let dock_right = center_x >= inset_rect.center().x;
            // Dock the restore button inside the 3D view without moving or
            // resizing the user's expanded touchpad when a panel is resized.
            let viewport = inset_rect.intersect(pill_bounds);
            let inset_rect = if viewport.width() >= PILL_SIZE.x + 2.0 * PAD_MARGIN
                && viewport.height() >= PILL_SIZE.y + 2.0 * PAD_MARGIN {
                viewport
            } else {
                inset_rect
            };
            let edge_margin = 8.0;
            let pill_x = if dock_right {
                (inset_rect.max.x - PILL_SIZE.x - edge_margin).max(inset_rect.min.x + edge_margin)
            } else {
                inset_rect.min.x + edge_margin
            };
            let pill_min_y = if dock_right {
                (inset_rect.min.y + 44.0).min(
                    (inset_rect.max.y - PILL_SIZE.y - PAD_MARGIN).max(inset_rect.min.y + PAD_MARGIN),
                )
            } else {
                inset_rect.min.y + PAD_MARGIN
            };
            let pill_max_y = (inset_rect.max.y - PILL_SIZE.y - PAD_MARGIN).max(pill_min_y);
            let pill_y = clamped_pos.y.clamp(pill_min_y, pill_max_y);
            let pill_rect = Rect::from_min_size(Pos2::new(pill_x, pill_y), PILL_SIZE);
            self.pill_rect = Some(pill_rect);

            let mut expanded_here = false;
            let pill_area = egui::Area::new(Id::new("virtual_mouse_restore_pill"))
                .order(Order::Tooltip)
                .fixed_pos(pill_rect.min)
                .interactable(true)
                .show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(PILL_SIZE, egui::Sense::click());
                    let down_on = resp.is_pointer_button_down_on()
                        || self.pill_touch.is_some()
                        || self.mouse_fallback_active;
                    let bg = if down_on {
                        with_opacity(theme::select_bg(), 242, opacity)
                    } else if resp.hovered() {
                        with_opacity(theme::hover_bg(), 238, opacity)
                    } else {
                        with_opacity(theme::panel_alt(), 232, opacity)
                    };
                    let stroke_col = if down_on {
                        theme::accent()
                    } else {
                        theme::divider()
                    };
                    let icon_col = if down_on {
                        theme::selection_text()
                    } else {
                        theme::text()
                    };
                    ui.painter().rect(
                        rect,
                        CornerRadius::same(14),
                        bg,
                        Stroke::new(1.0, apply_opacity(stroke_col, opacity)),
                        StrokeKind::Inside,
                    );
                    let icon_r = Rect::from_center_size(rect.center(), Vec2::splat(18.0));
                    rustudio_engine::ti::paint(
                        ui.painter(),
                        icon_r,
                        "mouse",
                        apply_opacity(icon_col, opacity),
                    );
                    let (released, at) =
                        ui.input(|i| (i.pointer.any_released(), i.pointer.interact_pos()));
                    let let_go = released
                        && self.pill_pressed
                        && at.is_some_and(|pt| rect.expand(8.0).contains(pt));
                    self.pill_pressed = resp.is_pointer_button_down_on()
                        || (self.pill_pressed && !released && ui.input(|i| i.pointer.any_down()));
                    if resp.clicked() || let_go {
                        expanded_here = true;
                    }
                });
            ctx.move_to_top(pill_area.response.layer_id);
            if expanded_here {
                self.collapsed = false;
                self.pill_pressed = false;
                self.persist_layout();
                android_bridge::haptic(HapticKind::Tick);
                self.sync_soft_cursor(true);
                ctx.request_repaint();
            }
            return;
        }

        if self.sync_soft_cursor(true) {
            ctx.request_repaint();
        }
        self.pill_rect = None;

        let pad_rect = Rect::from_min_size(clamped_pos, pad_size);
        let grip_rect = Rect::from_min_max(
            pad_rect.min,
            Pos2::new(pad_rect.max.x, pad_rect.min.y + GRIP_HEIGHT),
        );
        let hide_rect = Rect::from_min_size(
            Pos2::new(grip_rect.max.x - 30.0, grip_rect.min.y + 3.0),
            Vec2::new(26.0, GRIP_HEIGHT - 6.0),
        );
        let resize_rect = Rect::from_min_max(
            Pos2::new(
                pad_rect.max.x - RESIZE_HIT_SIZE,
                pad_rect.max.y - RESIZE_HIT_SIZE,
            ),
            pad_rect.max,
        );
        let btn_row_rect = Rect::from_min_max(
            Pos2::new(
                pad_rect.min.x + INNER_PAD,
                pad_rect.max.y - INNER_PAD - BTN_ROW_HEIGHT,
            ),
            Pos2::new(pad_rect.max.x - INNER_PAD - 14.0, pad_rect.max.y - INNER_PAD),
        );
        let trackpad_rect = Rect::from_min_max(
            Pos2::new(pad_rect.min.x + INNER_PAD, grip_rect.max.y + INNER_PAD * 0.5),
            Pos2::new(pad_rect.max.x - INNER_PAD, btn_row_rect.min.y - INNER_PAD),
        );

        let gap = 4.0;
        let avail_btn_w = (btn_row_rect.width() - gap * 3.0).max(80.0);
        let lmb_w = avail_btn_w * 0.32;
        let lock_w = avail_btn_w * 0.18;
        let rmb_w = avail_btn_w * 0.28;
        let mmb_w = (avail_btn_w - lmb_w - lock_w - rmb_w).max(20.0);

        let mut bx = btn_row_rect.min.x;
        let lmb_rect = Rect::from_min_size(
            Pos2::new(bx, btn_row_rect.min.y),
            Vec2::new(lmb_w, BTN_ROW_HEIGHT),
        );
        bx += lmb_w + gap;
        let lock_rect = Rect::from_min_size(
            Pos2::new(bx, btn_row_rect.min.y),
            Vec2::new(lock_w, BTN_ROW_HEIGHT),
        );
        bx += lock_w + gap;
        let rmb_rect = Rect::from_min_size(
            Pos2::new(bx, btn_row_rect.min.y),
            Vec2::new(rmb_w, BTN_ROW_HEIGHT),
        );
        bx += rmb_w + gap;
        let mmb_rect = Rect::from_min_size(
            Pos2::new(bx, btn_row_rect.min.y),
            Vec2::new(mmb_w, BTN_ROW_HEIGHT),
        );

        self.pad_rect = Some(pad_rect);
        self.grip_rect = grip_rect;
        self.hide_rect = hide_rect;
        self.resize_rect = resize_rect;
        self.trackpad_rect = trackpad_rect;
        self.lmb_rect = lmb_rect;
        self.lock_rect = lock_rect;
        self.rmb_rect = rmb_rect;
        self.mmb_rect = mmb_rect;

        // Render as an interactable Area on Order::Tooltip (and promote to top)
        // so it stays above panels, drawers, popups, and menus, while remaining
        // below the Order::Debug virtual cursor.
        let tap_dragging = self.tap_drag_touch.is_some();
        let active_tp: Vec<Pos2> = self
            .pad_touches
            .values()
            .filter_map(|r| match r {
                PadTouchRole::Trackpad { last, .. } => Some(*last),
                _ => None,
            })
            .collect();
        let lmb_active = (self.held_buttons & BUTTON_PRIMARY) != 0;
        let rmb_active = (self.held_buttons & BUTTON_SECONDARY) != 0;
        let mmb_active = (self.held_buttons & BUTTON_TERTIARY) != 0;
        let drag_lock = self.drag_lock;
        let resizing = self
            .pad_touches
            .values()
            .any(|r| matches!(r, PadTouchRole::Resize { .. }));

        let pad_area = egui::Area::new(Id::new("virtual_mouse_pad"))
            .order(Order::Tooltip)
            .fixed_pos(pad_rect.min)
            .interactable(true)
            .show(ctx, |ui| {
                let _ = ui.allocate_exact_size(pad_size, egui::Sense::click_and_drag());
                let painter = ui.painter();

                let panel = theme::panel();
                let chrome = theme::menu_bar();
                let input_bg = theme::panel_dark();
                let pill_bg = theme::panel_alt();
                let border = theme::divider();
                let text = theme::text();
                let text_dim = theme::text_dim();
                let accent = theme::accent();
                let accent_hover = theme::select();
                let text_on_accent = theme::on_accent();

                painter.rect(
                    pad_rect,
                    CornerRadius::same(10),
                    with_opacity(panel, 236, opacity),
                    Stroke::new(1.0, apply_opacity(border, opacity)),
                    StrokeKind::Inside,
                );

                // Grip header strip
                painter.rect(
                    grip_rect,
                    CornerRadius {
                        nw: 10,
                        ne: 10,
                        sw: 0,
                        se: 0,
                    },
                    with_opacity(chrome, 242, opacity),
                    Stroke::NONE,
                    StrokeKind::Inside,
                );
                // 2×3 grip dots
                let dot_color = apply_opacity(text_dim, opacity);
                for row in 0..2 {
                    for col in 0..3 {
                        let c = Pos2::new(
                            grip_rect.min.x + 10.0 + (col as f32) * 4.5,
                            grip_rect.center().y - 2.5 + (row as f32) * 5.0,
                        );
                        painter.circle_filled(c, 1.2, dot_color);
                    }
                }
                painter.text(
                    Pos2::new(grip_rect.min.x + 28.0, grip_rect.center().y),
                    Align2::LEFT_CENTER,
                    "Virtual Mouse",
                    FontId::proportional(11.0),
                    apply_opacity(text, opacity),
                );

                // Minimize button ("—")
                painter.rect(
                    hide_rect,
                    CornerRadius::same(5),
                    with_opacity(pill_bg, 232, opacity),
                    Stroke::new(1.0, apply_opacity(border, opacity)),
                    StrokeKind::Inside,
                );
                rustudio_engine::ti::paint(
                    painter,
                    Rect::from_center_size(hide_rect.center(), Vec2::splat(14.0)),
                    "minus",
                    apply_opacity(text, opacity),
                );

                // Recessed trackpad surface (with accent border highlight during double-tap drag)
                let tp_border = if tap_dragging {
                    Stroke::new(1.8, apply_opacity(accent, opacity))
                } else {
                    Stroke::new(1.0, apply_opacity(border, opacity))
                };
                painter.rect(
                    trackpad_rect,
                    CornerRadius::same(7),
                    with_opacity(input_bg, 232, opacity),
                    tp_border,
                    StrokeKind::Inside,
                );
                if active_tp.is_empty() {
                    painter.text(
                        trackpad_rect.center(),
                        Align2::CENTER_CENTER,
                        "Slide • Tap • 2-Finger Scroll",
                        FontId::proportional(10.0),
                        apply_opacity(text_dim, opacity),
                    );
                } else {
                    for tp in active_tp {
                        if !trackpad_rect.contains(tp) {
                            continue;
                        }
                        let p = trackpad_rect.shrink(9.0).clamp(tp);
                        painter.circle_filled(p, 9.0, with_opacity(accent, 70, opacity));
                        painter.circle_stroke(
                            p,
                            9.0,
                            Stroke::new(1.2, apply_opacity(accent_hover, opacity)),
                        );
                    }
                }

                // Bottom button row: LMB, Lock, RMB, MMB
                let paint_btn = |rect: Rect, label: &str, active: bool| {
                    let fill = if active {
                        apply_opacity(accent, opacity)
                    } else {
                        with_opacity(pill_bg, 236, opacity)
                    };
                    let btn_border = if active {
                        apply_opacity(accent_hover, opacity)
                    } else {
                        apply_opacity(border, opacity)
                    };
                    let text_col = if active {
                        apply_opacity(text_on_accent, opacity)
                    } else {
                        apply_opacity(text, opacity)
                    };
                    painter.rect(
                        rect,
                        CornerRadius::same(6),
                        fill,
                        Stroke::new(1.0, btn_border),
                        StrokeKind::Inside,
                    );
                    painter.text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        label,
                        FontId::proportional(11.0),
                        text_col,
                    );
                };

                paint_btn(lmb_rect, "LMB", lmb_active);
                {
                    let fill = if drag_lock {
                        apply_opacity(accent, opacity)
                    } else {
                        with_opacity(pill_bg, 236, opacity)
                    };
                    let btn_border = if drag_lock {
                        apply_opacity(accent_hover, opacity)
                    } else {
                        apply_opacity(border, opacity)
                    };
                    let icon_col = if drag_lock {
                        apply_opacity(text_on_accent, opacity)
                    } else {
                        apply_opacity(text, opacity)
                    };
                    painter.rect(
                        lock_rect,
                        CornerRadius::same(6),
                        fill,
                        Stroke::new(1.0, btn_border),
                        StrokeKind::Inside,
                    );
                    rustudio_engine::ti::paint(
                        painter,
                        Rect::from_center_size(lock_rect.center(), Vec2::splat(15.0)),
                        if drag_lock { "lock" } else { "lock-open" },
                        icon_col,
                    );
                }
                paint_btn(rmb_rect, "RMB", rmb_active);
                paint_btn(mmb_rect, "MMB", mmb_active);

                // Crisp diagonal resize grip ticks in the bottom-right corner.
                let grip_col = apply_opacity(
                    if resizing { accent } else { text_dim },
                    opacity,
                );
                let br = pad_rect.max - Vec2::splat(3.5);
                for d in [4.0f32, 8.0, 12.0] {
                    painter.line_segment(
                        [Pos2::new(br.x - d, br.y), Pos2::new(br.x, br.y - d)],
                        Stroke::new(1.3, grip_col),
                    );
                }
            });
        ctx.move_to_top(pad_area.response.layer_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{RawInput, TouchDeviceId};

    static TEST_GUARD: Mutex<()> = Mutex::new(());

    #[allow(dead_code)]
    struct TestEnvGuard<'a>(std::sync::MutexGuard<'a, ()>);

    impl Drop for TestEnvGuard<'_> {
        fn drop(&mut self) {
            *VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner()) = VirtualMouseState::new();
            QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
            rustudio_engine::mouse_lock::set_virtual_mouse_active(false);
            rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
            rs::set_virtual_mouse_enabled(false);
            rs::set_virtual_mouse_sensitivity("1.0x");
            rs::set_virtual_mouse_auto_hide(true);
            rs::set_virtual_mouse_tap_click(true);
            rs::set_virtual_mouse_double_tap_drag(true);
            rs::set_virtual_mouse_two_finger_rmb(true);
            rs::set_virtual_mouse_natural_scroll(false);
            rs::set_virtual_mouse_scroll_speed("1.0x");
            rs::set_virtual_mouse_opacity_pct(90);
        }
    }

    fn begin_test() -> TestEnvGuard<'static> {
        let g = TestEnvGuard(TEST_GUARD.lock().unwrap_or_else(|e| e.into_inner()));
        reset_global_state();
        g
    }

    fn reset_global_state() {
        *VIRTUAL_MOUSE.lock().unwrap_or_else(|e| e.into_inner()) = VirtualMouseState::new();
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).clear();
        rustudio_engine::mouse_lock::set_virtual_mouse_active(false);
        rustudio_engine::mouse_lock::clear_virtual_mouse_frame_buttons();
        rs::set_virtual_mouse_enabled(true);
        rs::set_virtual_mouse_sensitivity("1.0x");
        rs::set_virtual_mouse_auto_hide(true);
        rs::set_virtual_mouse_tap_click(true);
        rs::set_virtual_mouse_double_tap_drag(true);
        rs::set_virtual_mouse_two_finger_rmb(true);
        rs::set_virtual_mouse_natural_scroll(false);
        rs::set_virtual_mouse_scroll_speed("1.0x");
        rs::set_virtual_mouse_opacity_pct(90);
    }

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        ctx
    }

    fn touch_ev(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(id),
            phase,
            pos,
            force: None,
        }
    }

    fn run_show(ctx: &egui::Context, vm: &mut VirtualMousePad, screen: Rect) {
        let raw = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            vm.show(ui.ctx(), screen, false);
        });
        out.textures_delta.clear();
    }

    fn pump_frame(
        ctx: &egui::Context,
        vm: &mut VirtualMousePad,
        screen: Rect,
        events: Vec<Event>,
    ) -> RawInput {
        let mut raw = RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        };
        vm.process_touches(ctx, &mut raw, false);
        before_frame(ctx, &mut raw);
        raw
    }

    #[test]
    fn collapsed_pill_avoids_side_docks_without_changing_pad_layout() {
        let _g = begin_test();
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(926., 428.));
        let viewport = Rect::from_min_max(Pos2::new(300., 96.), Pos2::new(730., 398.));
        let mut vm = VirtualMousePad::new();
        vm.collapsed = true;
        for x in [10., 545.] {
            let pos = Pos2::new(x, 105.);
            vm.pos = Some(pos);
            let raw = RawInput { screen_rect: Some(screen), ..Default::default() };
            let mut output = ctx.run_ui(raw, |ui| vm.show_with_pill_bounds(ui.ctx(), screen, false, viewport));
            output.textures_delta.clear();
            assert!(viewport.contains_rect(vm.pill_rect().unwrap()));
            assert_eq!(vm.pos, Some(pos));
        }
    }

    #[test]
    fn pill_and_pad_rects_are_exported_above_other_ui() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();

        run_show(&ctx, &mut vm, screen);
        run_show(&ctx, &mut vm, screen);
        let pad_rect = vm.pad_rect().expect("pad_rect exported when expanded");
        assert_eq!(vm.active_rect(), Some(pad_rect));
        assert_eq!(vm.pill_rect(), None);
        assert_eq!(
            ctx.layer_id_at(pad_rect.center()).map(|l| l.order),
            Some(Order::Tooltip),
            "expanded pad must sit on Order::Tooltip above other UI"
        );

        vm.collapsed = true;
        run_show(&ctx, &mut vm, screen);
        run_show(&ctx, &mut vm, screen);
        let pill_rect = vm.pill_rect().expect("pill_rect exported when collapsed");
        assert_eq!(vm.active_rect(), Some(pill_rect));
        assert_eq!(vm.pad_rect(), None);
        assert_eq!(
            ctx.layer_id_at(pill_rect.center()).map(|l| l.order),
            Some(Order::Tooltip),
            "restore pill must sit on Order::Tooltip above other UI"
        );
    }

    #[test]
    fn collapse_and_expand_pill_with_two_frame_cooldown_stripping() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        vm.collapsed = true;
        run_show(&ctx, &mut vm, screen);
        // Drain initial soft_cursor=false op.
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);
        assert!(!is_virtual_mouse_active());

        let pill_center = vm.pill_rect().expect("pill rect").center();

        // Touch down on pill with paired synthetic pointer events -> stripped, still collapsed.
        let mut raw_down = RawInput {
            screen_rect: Some(screen),
            events: vec![
                touch_ev(1, TouchPhase::Start, pill_center),
                Event::PointerMoved(pill_center),
                Event::PointerButton {
                    pos: pill_center,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_down, false);
        assert!(raw_down.events.is_empty(), "pill press must not leak: {:?}", raw_down.events);
        assert!(vm.collapsed);

        // Touch release on pill -> expands pad, activates soft cursor, strips synthetic release.
        let mut raw_up = RawInput {
            screen_rect: Some(screen),
            events: vec![
                touch_ev(1, TouchPhase::End, pill_center),
                Event::PointerButton {
                    pos: pill_center,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_up, false);
        assert!(raw_up.events.is_empty(), "pill release must not leak: {:?}", raw_up.events);
        assert!(!vm.collapsed);
        before_frame(&ctx, &mut raw_up);
        assert!(is_virtual_mouse_active());

        // Render expanded pad, tap Hide ("—") to collapse back to pill.
        run_show(&ctx, &mut vm, screen);
        let hide_center = vm.hide_rect.center();
        let mut raw_hide = RawInput {
            screen_rect: Some(screen),
            events: vec![
                touch_ev(2, TouchPhase::Start, hide_center),
                touch_ev(2, TouchPhase::End, hide_center),
                Event::PointerMoved(hide_center),
                Event::PointerButton {
                    pos: hide_center,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw_hide, false);
        assert!(raw_hide.events.is_empty(), "hide tap must not leak");
        assert!(vm.collapsed);
        before_frame(&ctx, &mut raw_hide);
        assert!(!is_virtual_mouse_active());

        // Next 2 frames strip delayed synthetic finger-up events via cooldown.
        for frame_i in 0..2 {
            let mut raw_delayed = RawInput {
                screen_rect: Some(screen),
                events: vec![Event::PointerButton {
                    pos: hide_center,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            };
            vm.process_touches(&ctx, &mut raw_delayed, false);
            assert!(
                raw_delayed.events.is_empty(),
                "cooldown frame {frame_i} must strip delayed synthetic pointer-up"
            );
        }
    }

    #[test]
    fn multitouch_lmb_rmb_mmb_chording_and_same_frame_raw_input() {
        let _g = begin_test();

        let ctx = test_ctx();
        ctx.set_pixels_per_point(2.0);
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let start_pos = cursor_pos().expect("initialized cursor");
        assert_eq!(start_pos, screen.center());

        let lmb = vm.lmb_rect.center();
        let mmb = vm.mmb_rect.center();
        let tp_start = vm.trackpad_rect.center();
        let tp_drag = tp_start + Vec2::new(20.0, -10.0);

        // Hold LMB + drag trackpad on same frame -> MouseMoved in physical px (dx*ppp, dy*ppp)
        // AND PointerMoved in logical points (dx, dy) AND PointerButton Primary press!
        let raw = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(10, TouchPhase::Start, lmb),
                touch_ev(11, TouchPhase::Start, tp_start),
                touch_ev(11, TouchPhase::Move, tp_drag),
                Event::PointerMoved(tp_drag),
                Event::PointerButton {
                    pos: lmb,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert!(raw.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: true, .. }
        )));
        assert!(raw.events.iter().any(|e| matches!(
            e,
            Event::MouseMoved(d) if (d.x - 40.0).abs() < 1e-3 && (d.y + 20.0).abs() < 1e-3
        )), "expected physical pixel MouseMoved(40, -20), got {:?}", raw.events);
        let moved_pos = cursor_pos().unwrap();
        assert!((moved_pos.x - (start_pos.x + 20.0)).abs() < 1e-3);
        assert!((moved_pos.y - (start_pos.y - 10.0)).abs() < 1e-3);

        // Release both LMB and trackpad.
        let raw_up = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(11, TouchPhase::End, tp_drag),
                touch_ev(10, TouchPhase::End, lmb),
            ],
        );
        assert!(raw_up.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }
        )));

        // MMB press + release.
        let raw_mmb = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(12, TouchPhase::Start, mmb),
                touch_ev(12, TouchPhase::End, mmb),
            ],
        );
        let mmb_edges: Vec<bool> = raw_mmb
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerButton { button: PointerButton::Middle, pressed, .. } => Some(*pressed),
                _ => None,
            })
            .collect();
        assert_eq!(mmb_edges, vec![true, false]);
    }

    #[test]
    fn tap_to_click_and_double_tap_hold_drag() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let tp = vm.trackpad_rect.center();

        // 1-finger quick tap -> LMB press + release.
        let raw_tap = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(20, TouchPhase::Start, tp),
                touch_ev(20, TouchPhase::End, tp + Vec2::new(2.0, 1.0)),
            ],
        );
        let tap_edges: Vec<bool> = raw_tap
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerButton { button: PointerButton::Primary, pressed, .. } => Some(*pressed),
                _ => None,
            })
            .collect();
        assert_eq!(tap_edges, vec![true, false]);

        // Immediate second tap-and-hold -> engages double-tap drag (LMB held while moving).
        let raw_dt = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(21, TouchPhase::Start, tp + Vec2::new(3.0, 2.0)),
                touch_ev(21, TouchPhase::Move, tp + Vec2::new(28.0, 12.0)),
            ],
        );
        assert!(vm.tap_drag_touch == Some(TouchId(21)));
        assert!(raw_dt.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: true, .. }
        )));
        assert!(!raw_dt.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }
        )));

        // Lift finger -> releases LMB cleanly.
        let raw_dt_up = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![touch_ev(21, TouchPhase::End, tp + Vec2::new(28.0, 12.0))],
        );
        assert!(vm.tap_drag_touch.is_none());
        assert!(raw_dt_up.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }
        )));
    }

    #[test]
    fn two_finger_scroll_and_two_finger_rmb_tap() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let f1 = vm.trackpad_rect.center() + Vec2::new(-16.0, 0.0);
        let f2 = vm.trackpad_rect.center() + Vec2::new(16.0, 0.0);

        // 1) 2-finger quick tap -> RMB click (no scroll).
        let raw_rmb = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(30, TouchPhase::Start, f1),
                touch_ev(31, TouchPhase::Start, f2),
                touch_ev(30, TouchPhase::End, f1 + Vec2::new(1.0, 1.0)),
                touch_ev(31, TouchPhase::End, f2 + Vec2::new(1.0, 1.0)),
            ],
        );
        let rmb_edges: Vec<bool> = raw_rmb
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerButton { button: PointerButton::Secondary, pressed, .. } => Some(*pressed),
                _ => None,
            })
            .collect();
        assert_eq!(rmb_edges, vec![true, false]);
        assert!(!raw_rmb.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })));

        // 2) 2-finger drag past deadzone -> MouseWheel(Line), NO RMB click on release.
        let raw_scroll = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(32, TouchPhase::Start, f1),
                touch_ev(33, TouchPhase::Start, f2),
                touch_ev(32, TouchPhase::Move, f1 + Vec2::new(0.0, -22.0)),
                touch_ev(33, TouchPhase::Move, f2 + Vec2::new(0.0, -22.0)),
                touch_ev(32, TouchPhase::End, f1 + Vec2::new(0.0, -22.0)),
                touch_ev(33, TouchPhase::End, f2 + Vec2::new(0.0, -22.0)),
            ],
        );
        assert!(raw_scroll.events.iter().any(|e| matches!(
            e,
            Event::MouseWheel { unit: MouseWheelUnit::Line, delta, .. } if delta.y < -0.5
        )), "expected MouseWheel Line delta, got {:?}", raw_scroll.events);
        assert!(!raw_scroll.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Secondary, .. }
        )));

        // Natural scroll reverses sign.
        rs::set_virtual_mouse_natural_scroll(true);
        let raw_nat = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(34, TouchPhase::Start, f1),
                touch_ev(35, TouchPhase::Start, f2),
                touch_ev(34, TouchPhase::Move, f1 + Vec2::new(0.0, -22.0)),
                touch_ev(35, TouchPhase::Move, f2 + Vec2::new(0.0, -22.0)),
                touch_ev(34, TouchPhase::End, f1 + Vec2::new(0.0, -22.0)),
                touch_ev(35, TouchPhase::End, f2 + Vec2::new(0.0, -22.0)),
            ],
        );
        assert!(raw_nat.events.iter().any(|e| matches!(
            e,
            Event::MouseWheel { unit: MouseWheelUnit::Line, delta, .. } if delta.y > 0.5
        )));
    }

    #[test]
    fn rmb_viewport_lock_freezes_cursor_and_restores_anchor() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        // Publish unobstructed viewport rect covering screen except pad_rect.
        let pad_rect = vm.pad_rect().unwrap();
        ctx.data_mut(|d| {
            d.insert_temp(Id::new(VM_VIEWPORT_ZONES_KEY), (screen, vec![pad_rect]));
        });
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let anchor = cursor_pos().unwrap();
        assert!(is_over_unobstructed_viewport(&ctx, anchor));

        let rmb = vm.rmb_rect.center();
        let tp = vm.trackpad_rect.center();

        // Press RMB over unobstructed viewport -> engages locked_look.
        let _ = pump_frame(&ctx, &mut vm, screen, vec![touch_ev(40, TouchPhase::Start, rmb)]);
        assert!(is_locked_look(), "RMB over unobstructed viewport must engage locked_look");

        // Drag on trackpad while RMB held -> emits MouseMoved ONLY, cursor stays frozen at anchor.
        let raw_drag = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(41, TouchPhase::Start, tp),
                touch_ev(41, TouchPhase::Move, tp + Vec2::new(30.0, -15.0)),
            ],
        );
        assert!(raw_drag.events.iter().any(|e| matches!(e, Event::MouseMoved(d) if d.x > 0.0 && d.y < 0.0)));
        assert!(!raw_drag.events.iter().any(|e| matches!(e, Event::PointerMoved(_))));
        assert_eq!(cursor_pos(), Some(anchor));

        // Release RMB -> unlocks and restores cursor anchor + emits PointerButton release.
        let raw_rel = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(41, TouchPhase::End, tp + Vec2::new(30.0, -15.0)),
                touch_ev(40, TouchPhase::End, rmb),
            ],
        );
        assert!(!is_locked_look());
        assert_eq!(cursor_pos(), Some(anchor));
        assert!(raw_rel.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { pos, button: PointerButton::Secondary, pressed: false, .. } if *pos == anchor
        )));
    }

    #[test]
    fn cursor_visibility_hiding_and_motion_coalescing() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        // Output hook + mouse_lock sync cursor_hidden.
        let _ = ctx.run_ui(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::CursorVisible(false));
            },
        );
        assert!(is_cursor_hidden());

        // While hidden, soft moves still emit raw MouseMoved (for ShiftLock/FP) but freeze logical pos.
        let pos_before = cursor_pos().unwrap();
        on_soft_mouse_capture(ACTION_MOVE, 10.0, 5.0, 0, 0, 0.0, 0.0);
        on_soft_mouse_capture(ACTION_MOVE, 6.0, -2.0, 0, 0, 0.0, 0.0);
        // Both pure-motion ops must coalesce into a single MouseMoved(16, 3)!
        let mut raw = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        before_frame(&ctx, &mut raw);
        let mouse_moves: Vec<Vec2> = raw
            .events
            .iter()
            .filter_map(|e| match *e {
                Event::MouseMoved(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(mouse_moves, vec![Vec2::new(16.0, 3.0)]);
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerMoved(_))));
        assert_eq!(cursor_pos(), Some(pos_before));

        // Restore visibility via mouse_lock::set_cursor_visible.
        rustudio_engine::mouse_lock::set_cursor_visible(true);
        assert!(!is_cursor_hidden());
    }

    #[test]
    fn desktop_mouse_fallback_drives_pad_when_no_touch_events() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let start_pos = cursor_pos().unwrap();
        let tp = vm.trackpad_rect.center();

        // Desktop mouse press + drag + release on trackpad (zero Event::Touch).
        let raw = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                Event::PointerButton {
                    pos: tp,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                Event::PointerMoved(tp + Vec2::new(15.0, 8.0)),
                Event::PointerButton {
                    pos: tp + Vec2::new(15.0, 8.0),
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        // Real mouse events on pad were stripped; virtual cursor moved by (+15, +8).
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == tp + Vec2::new(15.0, 8.0))));
        let end_pos = cursor_pos().unwrap();
        assert!((end_pos.x - (start_pos.x + 15.0)).abs() < 1e-3);
        assert!((end_pos.y - (start_pos.y + 8.0)).abs() < 1e-3);
    }

    #[test]
    fn lock_button_latches_and_unlatches_lmb() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let lock = vm.lock_rect.center();
        let raw_on = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(50, TouchPhase::Start, lock),
                touch_ev(50, TouchPhase::End, lock),
            ],
        );
        assert!(vm.drag_lock);
        assert!(raw_on.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: true, .. }
        )));

        let raw_off = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(51, TouchPhase::Start, lock),
                touch_ev(51, TouchPhase::End, lock),
            ],
        );
        assert!(!vm.drag_lock);
        assert!(raw_off.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { button: PointerButton::Primary, pressed: false, .. }
        )));
    }

    #[test]
    fn simultaneous_outside_touch_preserves_outside_events_and_strips_pad_coords() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let lmb = vm.lmb_rect.center();
        let outside = Pos2::new(50.0, 50.0);
        let mut raw = RawInput {
            screen_rect: Some(screen),
            events: vec![
                touch_ev(60, TouchPhase::Start, lmb),
                touch_ev(61, TouchPhase::Start, outside),
                Event::PointerMoved(lmb),
                Event::PointerMoved(outside),
                Event::PointerButton {
                    pos: lmb,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
                Event::PointerButton {
                    pos: outside,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        vm.process_touches(&ctx, &mut raw, false);
        assert!(raw.events.iter().any(|e| matches!(e, Event::Touch { id, .. } if *id == TouchId(61))));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::Touch { id, .. } if *id == TouchId(60))));
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == outside)));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == lmb)));
        assert!(raw.events.iter().any(|e| matches!(e, Event::PointerButton { pos, .. } if *pos == outside)));
        assert!(!raw.events.iter().any(|e| matches!(e, Event::PointerButton { pos, .. } if *pos == lmb)));
    }

    #[test]
    fn grip_drag_resize_and_auto_hide_behave_cleanly() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let orig_rect = vm.pad_rect().unwrap();

        // Grip drag moves pad position.
        let grip = vm.grip_rect.center();
        let _ = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(70, TouchPhase::Start, grip),
                touch_ev(70, TouchPhase::Move, grip + Vec2::new(-80.0, -40.0)),
                touch_ev(70, TouchPhase::End, grip + Vec2::new(-80.0, -40.0)),
            ],
        );
        run_show(&ctx, &mut vm, screen);
        let moved_rect = vm.pad_rect().unwrap();
        assert!((moved_rect.min.x - (orig_rect.min.x - 80.0)).abs() < 1.0);
        assert!((moved_rect.min.y - (orig_rect.min.y - 40.0)).abs() < 1.0);

        // Resize grip grows pad within [MIN_PAD_SIZE, MAX_PAD_SIZE].
        let rz = vm.resize_rect.center();
        let _ = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(71, TouchPhase::Start, rz),
                touch_ev(71, TouchPhase::Move, rz + Vec2::new(40.0, 30.0)),
                touch_ev(71, TouchPhase::End, rz + Vec2::new(40.0, 30.0)),
            ],
        );
        run_show(&ctx, &mut vm, screen);
        let resized_rect = vm.pad_rect().unwrap();
        assert!((resized_rect.width() - (PAD_WIDTH + 40.0)).abs() < 1.0);
        assert!((resized_rect.height() - (PAD_HEIGHT + 30.0)).abs() < 1.0);

        // Layout round-trip preserves pos, size, collapsed.
        let saved_layout = vm.to_layout();
        let restored = VirtualMousePad::from_layout(saved_layout);
        assert_eq!(restored.pos, vm.pos);
        assert_eq!(restored.size, vm.size);
        assert_eq!(restored.collapsed, vm.collapsed);

        // Auto-hide when keyboard open or physical mouse detected.
        assert!(!vm.is_visible(true));
        on_hardware_mouse_detected(true);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);
        assert!(is_physical_mouse_active());
        // Physical hardware mouse must also enable playtest mouse look even if
        // OS pointer capture is unavailable/denied (e.g. HyperOS / Android 16).
        assert!(rustudio_engine::mouse_lock::virtual_mouse_active());
        assert!(!vm.is_visible(false));
        rs::set_virtual_mouse_auto_hide(false);
        assert!(vm.is_visible(false));
    }

    #[test]
    fn ios_pointer_moves_clicks_scrolls_and_releases_without_a_second_cursor() {
        let _g = begin_test();
        let ctx = test_ctx();
        let mut pad = VirtualMousePad::new();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(900., 600.));
        let pos = Pos2::new(200., 150.);
        let _ = pump_frame(&ctx, &mut pad, screen, vec![]);
        let ppp = ctx.pixels_per_point();
        let (x, y) = (pos.x * ppp, pos.y * ppp);
        on_ios_mouse(0, 0, x, y, 0., 0.);
        let raw = pump_frame(&ctx, &mut pad, screen, vec![]);
        assert!(raw.events.contains(&Event::PointerMoved(pos)));
        assert!(is_physical_mouse_active());
        assert!(rustudio_engine::mouse_lock::virtual_mouse_active());
        assert_eq!(cursor_pos(), None, "UIKit alone draws the hardware pointer");

        for (mask, button) in [(1, PointerButton::Primary), (4, PointerButton::Middle)] {
            on_ios_mouse(0, mask, x, y, 0., 0.);
            on_ios_mouse(0, mask, x, y, 0., 0.);
            on_ios_mouse(0, 0, x, y, 0., 0.);
            let raw = pump_frame(&ctx, &mut pad, screen, vec![]);
            let clicks: Vec<_> = raw.events.iter().filter_map(|e| match e {
                Event::PointerButton { button: b, pressed, pos: p, .. } if *b == button && *p == pos => Some(*pressed),
                _ => None,
            }).collect();
            assert_eq!(clicks, vec![true, false]);
        }
        on_ios_mouse(2, 0, x, y, -0.5, 2.);
        let wheel = pump_frame(&ctx, &mut pad, screen, vec![]);
        assert!(wheel.events.iter().any(|e| matches!(e,
            Event::MouseWheel { unit: MouseWheelUnit::Line, delta, .. } if *delta == Vec2::new(-0.5, 2.)
        )));
        on_ios_mouse(0, 2, x, y, 0., 0.);
        let press = pump_frame(&ctx, &mut pad, screen, vec![]);
        assert!(press.events.iter().any(|e| matches!(e, Event::PointerButton {
            button: PointerButton::Secondary, pressed: true, .. })));
        // Bounded fallback before the OS grants lock, then raw locked movement.
        on_ios_mouse(0, 2, x + 5., y, 5., 0.);
        on_ios_mouse(1, 2, -1., -1., 3., -2.);
        let drag = pump_frame(&ctx, &mut pad, screen, vec![]);
        assert!(drag.events.contains(&Event::MouseMoved(Vec2::new(8., -2.))));
        assert!(!drag.events.iter().any(|e| matches!(e, Event::PointerMoved(_))));
        on_ios_mouse(3, 0, -1., -1., 0., 0.);
        let exit = pump_frame(&ctx, &mut pad, screen, vec![]);
        assert!(exit.events.iter().any(|e| matches!(e, Event::PointerButton {
            button: PointerButton::Secondary, pressed: false, pos: p, .. } if *p == pos)));
        assert_eq!(exit.events.last(), Some(&Event::PointerGone));
        assert!(!is_physical_mouse_active());
        assert!(!is_locked_look());

        on_ios_mouse(0, 0, x, y, 0., 0.);
        on_ios_mouse(4, 0, -1., -1., 0., 0.);
        let touch = touch_ev(12, TouchPhase::Start, Pos2::new(12., 12.));
        let handoff = pump_frame(&ctx, &mut pad, screen, vec![touch.clone()]);
        assert!(handoff.events.contains(&touch));
        assert!(!handoff.events.contains(&Event::PointerGone));
        assert!(!is_physical_mouse_active());
    }

    #[test]
    fn android_winit_to_pointer_capture_rmb_drag_keeps_position_and_streams_deltas() {
        let _g = begin_test();

        let ctx = test_ctx();
        let portrait = Rect::from_min_max(Pos2::ZERO, Pos2::new(360.0, 800.0));
        let landscape = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 360.0));
        let mut vm = VirtualMousePad::new();

        // First frame initializes in portrait (center = 180, 400).
        let _ = pump_frame(&ctx, &mut vm, portrait, vec![]);

        // Physical hardware mouse is detected (auto-hides soft virtual touchpad).
        on_hardware_mouse_detected(true);
        let _ = pump_frame(&ctx, &mut vm, landscape, vec![]);
        run_show(&ctx, &mut vm, landscape);

        // Rotate to landscape and move/press RMB via uncaptured winit events at (620, 140).
        let rmb_pos = Pos2::new(620.0, 140.0);
        let _ = pump_frame(
            &ctx,
            &mut vm,
            landscape,
            vec![
                Event::PointerMoved(rmb_pos),
                Event::PointerButton {
                    pos: rmb_pos,
                    button: PointerButton::Secondary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(cursor_pos(), None, "uncaptured hardware mouse uses the native OS cursor");
        assert!(is_locked_look(), "RMB press over viewport should engage locked_look");

        // Android grants pointer capture mid-drag and delivers captured ACTION_MOVE + ACTION_HOVER_MOVE.
        on_pointer_capture_changed(true);
        on_mouse_capture(ACTION_MOVE, 24.0, -12.0, BUTTON_SECONDARY, 0, 0.0, 0.0, -1.0, -1.0, true);
        on_mouse_capture(ACTION_HOVER_MOVE, 10.0, 4.0, BUTTON_SECONDARY, 0, 0.0, 0.0, -1.0, -1.0, true);
        let raw_drag = pump_frame(&ctx, &mut vm, landscape, vec![]);
        let secondary_presses = raw_drag
            .events
            .iter()
            .filter(|e| matches!(e, Event::PointerButton { button: PointerButton::Secondary, pressed: true, .. }))
            .count();
        assert_eq!(secondary_presses, 0, "entering capture while RMB is held must not inject duplicate press");
        let total_delta: Vec2 = raw_drag
            .events
            .iter()
            .filter_map(|e| match e {
                Event::MouseMoved(d) => Some(*d),
                _ => None,
            })
            .fold(Vec2::ZERO, |a, b| a + b);
        assert!((total_delta.x - 34.0).abs() < 1e-3 && (total_delta.y + 8.0).abs() < 1e-3, "got {total_delta:?}");
        assert_eq!(cursor_pos(), Some(rmb_pos), "cursor must not teleport away from RMB anchor");

        // Releasing RMB while captured restores anchor and clears locked_look, then returns to native cursor.
        on_mouse_capture(ACTION_BUTTON_RELEASE, 0.0, 0.0, 0, BUTTON_SECONDARY, 0.0, 0.0, -1.0, -1.0, true);
        on_pointer_capture_changed(false);
        let raw_rel = pump_frame(&ctx, &mut vm, landscape, vec![]);
        assert!(!is_locked_look());
        assert_eq!(cursor_pos(), None);
        assert!(raw_rel.events.iter().any(|e| matches!(
            e,
            Event::PointerButton { pos, button: PointerButton::Secondary, pressed: false, .. }
            if *pos == rmb_pos
        )));
    }

    #[test]
    fn resize_cap_allows_large_pad_and_clamps_to_safe_area() {
        let _g = begin_test();

        let ctx = test_ctx();
        let big_screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(1600.0, 1000.0));
        let mut vm = VirtualMousePad::new();
        vm.pos = Some(Pos2::new(40.0, 40.0));
        run_show(&ctx, &mut vm, big_screen);

        // Grow well past the old 420x340 cap.
        let rz = vm.resize_rect.center();
        let _ = pump_frame(
            &ctx,
            &mut vm,
            big_screen,
            vec![
                touch_ev(80, TouchPhase::Start, rz),
                touch_ev(80, TouchPhase::Move, rz + Vec2::new(500.0, 380.0)),
                touch_ev(80, TouchPhase::End, rz + Vec2::new(500.0, 380.0)),
            ],
        );
        run_show(&ctx, &mut vm, big_screen);
        let grown = vm.pad_rect().unwrap();
        assert!(grown.width() > 650.0, "expected width > 650, got {}", grown.width());
        assert!(grown.height() > 500.0, "expected height > 500, got {}", grown.height());
        assert!(grown.width() <= MAX_PAD_SIZE.x);
        assert!(grown.height() <= MAX_PAD_SIZE.y);

        // Exceeding MAX_PAD_SIZE clamps cleanly to MAX_PAD_SIZE.
        let rz2 = vm.resize_rect.center();
        let _ = pump_frame(
            &ctx,
            &mut vm,
            big_screen,
            vec![
                touch_ev(81, TouchPhase::Start, rz2),
                touch_ev(81, TouchPhase::Move, rz2 + Vec2::new(2000.0, 2000.0)),
                touch_ev(81, TouchPhase::End, rz2 + Vec2::new(2000.0, 2000.0)),
            ],
        );
        run_show(&ctx, &mut vm, big_screen);
        let capped = vm.pad_rect().unwrap();
        assert!((capped.width() - MAX_PAD_SIZE.x).abs() < 1.0);
        assert!((capped.height() - MAX_PAD_SIZE.y).abs() < 1.0);

        // Shrinking the viewport clamps the pad inside the smaller safe area.
        let small_screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(600.0, 360.0));
        run_show(&ctx, &mut vm, small_screen);
        let clamped = vm.pad_rect().unwrap();
        assert!(clamped.width() <= small_screen.width() - PAD_MARGIN * 2.0 + 0.5);
        assert!(clamped.height() <= small_screen.height() - PAD_MARGIN * 2.0 + 0.5);
    }

    #[test]
    fn desktop_hover_over_pad_preserves_virtual_cursor_and_client_zones_allow_rmb_lock() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(1000.0, 600.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        // Hovering the desktop mouse over the pad buttons strips PointerMoved so
        // the virtual cursor does not lose hover over the Client viewport, while
        // moving outside the pad still passes through normally.
        let inside_pad = vm.lmb_rect.center();
        let outside_pad = Pos2::new(120.0, 120.0);
        let raw_hover = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![Event::PointerMoved(inside_pad), Event::PointerMoved(outside_pad)],
        );
        assert!(
            !raw_hover.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == inside_pad)),
            "hovering inside pad must not leak PointerMoved"
        );
        assert!(
            raw_hover.events.iter().any(|e| matches!(e, Event::PointerMoved(p) if *p == outside_pad)),
            "hovering outside pad must remain intact"
        );

        // Register an in-app PlayClient viewport on Order::Middle (floating window).
        let client_rect = Rect::from_min_size(Pos2::new(50.0, 50.0), Vec2::new(400.0, 300.0));
        let mut client_layer = None;
        for _ in 0..2 {
            let _ = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let area = egui::Area::new(Id::new("test_play_client_window"))
                        .order(Order::Middle)
                        .fixed_pos(client_rect.min)
                        .interactable(true)
                        .show(ui.ctx(), |ui| {
                            let _ = ui.allocate_exact_size(client_rect.size(), egui::Sense::click_and_drag());
                        });
                    client_layer = Some(area.response.layer_id);
                    vm.show(ui.ctx(), screen, false);
                },
            );
        }
        let client_layer = client_layer.expect("client layer");
        ctx.data_mut(|d| {
            d.insert_temp(Id::new(VM_VIEWPORT_ZONES_KEY), (Rect::NOTHING, Vec::<Rect>::new()));
            d.insert_temp(Id::new(VM_CLIENT_ZONES_KEY), vec![(client_rect, client_layer)]);
        });

        assert!(
            is_over_unobstructed_viewport(&ctx, client_rect.center()),
            "unobstructed in-app PlayClient viewport must allow virtual mouse RMB lock"
        );
        assert!(
            !is_over_unobstructed_viewport(&ctx, vm.pad_rect().unwrap().center()),
            "pad overlay on Order::Tooltip must still block RMB lock"
        );

        // Virtual mouse button events are recorded per frame in mouse_lock and cleared next idle frame.
        let lmb = vm.lmb_rect.center();
        let _ = pump_frame(&ctx, &mut vm, screen, vec![touch_ev(90, TouchPhase::Start, lmb)]);
        let btns = rustudio_engine::mouse_lock::virtual_mouse_frame_buttons();
        assert!(
            btns.iter().any(|&(_, b, pressed)| b == 1 && pressed),
            "expected recorded primary press, got {btns:?}"
        );
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);
        assert!(
            rustudio_engine::mouse_lock::virtual_mouse_frame_buttons().is_empty(),
            "idle frame must clear virtual_mouse_frame_buttons"
        );
        let _ = pump_frame(&ctx, &mut vm, screen, vec![touch_ev(90, TouchPhase::End, lmb)]);
        let btns_up = rustudio_engine::mouse_lock::virtual_mouse_frame_buttons();
        assert!(
            btns_up.iter().any(|&(_, b, pressed)| b == 1 && !pressed),
            "expected recorded primary release, got {btns_up:?}"
        );
    }

    #[test]
    fn entering_pointer_capture_strips_stale_winit_cancel_release_and_preserves_rmb_look() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        on_hardware_mouse_detected(true);
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let rmb_pos = Pos2::new(420.0, 180.0);
        let _ = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                Event::PointerMoved(rmb_pos),
                Event::PointerButton {
                    pos: rmb_pos,
                    button: PointerButton::Secondary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert!(is_locked_look());

        // Simulate Android cancelling the uncaptured stream on the exact frame
        // pointer capture activates while captured relative deltas arrive.
        on_pointer_capture_changed(true);
        on_mouse_capture(ACTION_MOVE, 18.0, -9.0, BUTTON_SECONDARY, 0, 0.0, 0.0, -1.0, -1.0, true);
        let raw_mid = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                Event::PointerMoved(Pos2::ZERO),
                Event::PointerButton {
                    pos: Pos2::ZERO,
                    button: PointerButton::Secondary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        assert!(is_locked_look(), "stale uncaptured cancel must not drop locked_look");
        assert!(
            !raw_mid.events.iter().any(|e| matches!(
                e,
                Event::PointerButton { button: PointerButton::Secondary, pressed: false, .. }
            )),
            "stale uncaptured cancel must not leak RMB release into egui: {:?}",
            raw_mid.events
        );
        assert!(
            raw_mid.events.iter().any(|e| matches!(e, Event::MouseMoved(d) if (d.x - 18.0).abs() < 1e-3 && (d.y + 9.0).abs() < 1e-3)),
            "captured relative deltas must still stream: {:?}",
            raw_mid.events
        );
        assert_eq!(cursor_pos(), Some(rmb_pos));
    }

    #[test]
    fn soft_virtual_mouse_rmb_look_survives_stray_hardware_mouse_and_capture_false_events() {
        let _g = begin_test();

        let ctx = test_ctx();
        let screen = Rect::from_min_max(Pos2::ZERO, Pos2::new(800.0, 400.0));
        let mut vm = VirtualMousePad::new();
        run_show(&ctx, &mut vm, screen);
        let pad_rect = vm.pad_rect().unwrap();
        ctx.data_mut(|d| {
            d.insert_temp(Id::new(VM_VIEWPORT_ZONES_KEY), (screen, vec![pad_rect]));
        });
        let _ = pump_frame(&ctx, &mut vm, screen, vec![]);

        let rmb = vm.rmb_rect.center();
        let tp = vm.trackpad_rect.center();
        let _ = pump_frame(&ctx, &mut vm, screen, vec![touch_ev(100, TouchPhase::Start, rmb)]);
        assert!(is_locked_look());

        // Stray hardware-mouse-off / capture-off callbacks while only soft virtual
        // mouse is active must not cancel RMB look or release held soft buttons.
        on_hardware_mouse_detected(false);
        on_pointer_capture_changed(false);
        let raw_drag = pump_frame(
            &ctx,
            &mut vm,
            screen,
            vec![
                touch_ev(101, TouchPhase::Start, tp),
                touch_ev(101, TouchPhase::Move, tp + Vec2::new(20.0, -10.0)),
            ],
        );
        assert!(is_locked_look(), "soft virtual mouse RMB look must stay active");
        assert!(
            !raw_drag.events.iter().any(|e| matches!(
                e,
                Event::PointerButton { button: PointerButton::Secondary, pressed: false, .. }
            )),
            "stray callbacks must not release soft RMB: {:?}",
            raw_drag.events
        );
        assert!(
            raw_drag.events.iter().any(|e| matches!(e, Event::MouseMoved(d) if d.x > 0.0 && d.y < 0.0)),
            "soft trackpad deltas must still stream: {:?}",
            raw_drag.events
        );
    }
}
