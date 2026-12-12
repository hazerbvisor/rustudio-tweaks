//! Platform bridge for touch/mobile browsers (`wasm32`) and native preview.
//!
//! Provides safe-area insets (`env(safe-area-inset-*)`), web haptics
//! (`navigator.vibrate`), clipboard/share helpers, `localStorage` persistence
//! for custom `MobileLayoutConfig`s, and automatic mobile-browser detection.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HapticKind {
    Tick = 0,
    Click = 1,
    Heavy = 2,
    Double = 3,
}

static HAPTICS_ENABLED: AtomicBool = AtomicBool::new(true);
static ORIENTATION_MODE: AtomicU8 = AtomicU8::new(0);
static NATIVE_KEYBOARD_ACCESSORY_HIDDEN: AtomicBool = AtomicBool::new(false);
static LAST_CLIPBOARD: Mutex<String> = Mutex::new(String::new());

/// Returns raw `[left, top, right, bottom]` safe-area insets in unzoomed
/// platform logical units (Android `dp`, iOS `pt`, Web CSS `px`).
///
/// Prefer [`safe_insets_for`] when positioning egui widgets so UI zoom
/// (`ctx.zoom_factor()`) is accounted for consistently.
pub fn safe_insets_dp(_ppp: f32) -> [f32; 4] {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::safe_insets_dp();
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::safe_insets_dp();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(insets) = read_js_insets("__rswSafeInsets") {
            return insets;
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    [0.0; 4]
}

/// Scales raw platform safe-area insets (Android `dp`, iOS `pt`, Web CSS `px`)
/// into egui logical points for the active `zoom_factor`.
pub fn scale_insets_for_zoom(insets: [f32; 4], zoom: f32) -> [f32; 4] {
    let z = if zoom.is_finite() { zoom.max(0.5) } else { 1.0 };
    insets.map(|v| if v.is_finite() { v.max(0.0) / z } else { 0.0 })
}

/// Returns `[left, top, right, bottom]` safe-area insets in egui logical points
/// (adjusted for `ctx.zoom_factor()`).
pub fn safe_insets_for(ctx: &egui::Context) -> [f32; 4] {
    scale_insets_for_zoom(safe_insets_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

/// Shrinks `rect` by `[left, top, right, bottom]` insets, clamping so the
/// resulting rectangle stays inside `rect` with positive width and height.
pub fn inset_rect(rect: egui::Rect, insets: [f32; 4]) -> egui::Rect {
    if !rect.is_positive() {
        return rect;
    }
    let [l, t, r, b] = insets.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let max_x = (rect.max.x - r).max(rect.min.x + 1.0);
    let max_y = (rect.max.y - b).max(rect.min.y + 1.0);
    let min_x = (rect.min.x + l).min(max_x - 1.0).max(rect.min.x);
    let min_y = (rect.min.y + t).min(max_y - 1.0).max(rect.min.y);
    egui::Rect::from_min_max(egui::pos2(min_x, min_y), egui::pos2(max_x, max_y))
}

/// Returns `ctx.content_rect()` shrunk by [`safe_insets_for`], keeping UI
/// clear of camera cutouts and system safe areas.
pub fn safe_rect_for(ctx: &egui::Context) -> egui::Rect {
    inset_rect(ctx.content_rect(), safe_insets_for(ctx))
}

/// Returns raw `[left, top, right, bottom]` safe-area insets for Roblox Play
/// mode in unzoomed platform logical units (symmetrical horizontal notch insets
/// and `bottom = 0` on landscape, matching Roblox's native client and Studio's
/// Device Simulator).
///
/// Prefer [`play_safe_insets_for`] when feeding egui-space viewports.
pub fn play_safe_insets_dp(_ppp: f32) -> [f32; 4] {
    #[cfg(target_os = "ios")]
    {
        let [l, t, r, b] = rustudio_core::ios_ffi::safe_insets_dp();
        let horiz = l.max(r);
        return if horiz > 0.0 { [horiz, t, horiz, 0.0] } else { [l, t, r, b] };
    }
    #[cfg(target_os = "android")]
    {
        let [l, t, r, b] = rustudio_core::android_ffi::safe_insets_dp();
        let horiz = l.max(r);
        return if horiz > 0.0 { [horiz, t, horiz, 0.0] } else { [l, t, r, b] };
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(insets) = read_js_insets("__rswPlaySafeInsets") {
            return insets;
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    safe_insets_dp(_ppp)
}

/// Returns `[left, top, right, bottom]` safe-area insets for Roblox Play mode
/// in egui logical points (adjusted for `ctx.zoom_factor()`).
pub fn play_safe_insets_for(ctx: &egui::Context) -> [f32; 4] {
    scale_insets_for_zoom(play_safe_insets_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

#[cfg(target_arch = "wasm32")]
fn read_js_insets(fn_name: &str) -> Option<[f32; 4]> {
    let win = web_sys::window()?;
    let fn_val = js_sys::Reflect::get(&win, &fn_name.into()).ok()?;
    let func = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val).ok()?;
    let arr_val = func.call0(&wasm_bindgen::JsValue::NULL).ok()?;
    let arr = js_sys::Array::from(&arr_val);
    if arr.length() < 4 {
        return None;
    }
    let l = arr.get(0).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let t = arr.get(1).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let r = arr.get(2).as_f64().unwrap_or(0.0).max(0.0) as f32;
    let b = arr.get(3).as_f64().unwrap_or(0.0).max(0.0) as f32;
    Some([l, t, r, b])
}

pub fn ime_height_dp(_ppp: f32) -> f32 {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::ime_height_dp();
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::ime_height_dp();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswImeHeight".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_f64().unwrap_or(0.0).max(0.0) as f32;
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    0.0
}

/// Scales a raw platform soft-keyboard / IME height (Android `dp`, iOS `pt`,
/// Web CSS `px`) into egui logical points for the active `zoom_factor`.
pub fn scale_ime_height_for_zoom(ime_h: f32, zoom: f32) -> f32 {
    let z = if zoom.is_finite() { zoom.max(0.5) } else { 1.0 };
    if ime_h.is_finite() { ime_h.max(0.0) / z } else { 0.0 }
}

/// Returns the soft-keyboard / IME height in egui logical points (adjusted for
/// `ctx.zoom_factor()`). Prefer this over [`ime_height_dp`] whenever comparing
/// against `ctx.content_rect()` or positioning egui widgets.
pub fn ime_height_for(ctx: &egui::Context) -> f32 {
    scale_ime_height_for_zoom(ime_height_dp(ctx.pixels_per_point()), ctx.zoom_factor())
}

pub fn is_ime_visible() -> bool {
    ime_height_dp(1.0) > 40.0
}

/// Returns `true` once when the browser's hidden text input lost focus
/// externally (e.g. user tapped iOS Safari's keyboard Done `✓` button).
pub fn take_input_blurred() -> bool {
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::take_input_blurred();
    }
    #[cfg(target_os = "android")]
    {
        let blurred = rustudio_core::android_ffi::take_input_blurred();
        if blurred {
            android_ime_state::note_blurred();
        }
        return blurred;
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswTakeInputBlurred".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    false
}

pub fn sync_keyboard(_wants_keyboard: bool) -> bool {
    false
}

#[cfg(target_os = "android")]
mod android_ime_state {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub struct State {
        pub shown: bool,
        pub shown_at: Option<Instant>,
        pub hide_since: Option<Instant>,
        pub last_focused: Option<eframe::egui::Id>,
        pub just_shown_now: bool,
        pub pending_blur: bool,
        pub last_ime_open: bool,
        pub logged_focus_drop: bool,
    }

    pub static STATE: Mutex<State> = Mutex::new(State {
        shown: false,
        shown_at: None,
        hide_since: None,
        last_focused: None,
        just_shown_now: false,
        pending_blur: false,
        last_ime_open: false,
        logged_focus_drop: false,
    });

    pub fn note_shown() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = true;
            st.shown_at = Some(Instant::now());
            st.hide_since = None;
            st.just_shown_now = true;
            st.pending_blur = false;
            st.logged_focus_drop = false;
        }
    }

    pub fn note_hidden() {
        if let Ok(mut st) = STATE.lock() {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            st.pending_blur = false;
            st.logged_focus_drop = false;
        }
    }

    pub fn note_blurred() {
        if let Ok(mut st) = STATE.lock() {
            let in_grace = st
                .shown_at
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(450));
            if !in_grace {
                st.pending_blur = true;
            }
        }
    }

    pub fn recently_shown(within: Duration) -> bool {
        STATE
            .lock()
            .ok()
            .and_then(|st| st.shown_at)
            .is_some_and(|t| t.elapsed() <= within)
    }
}

pub fn keyboard_recently_shown(within: std::time::Duration) -> bool {
    #[cfg(target_os = "android")]
    {
        return android_ime_state::recently_shown(within);
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = within;
        false
    }
}

/// Logs lightweight, zero-PII IME focus-loss / inset-crossing transitions on
/// iOS so keyboard issues show up directly in mobile telemetry logs.
#[cfg(target_os = "ios")]
pub fn track_ios_ime_telemetry(ctx: &eframe::egui::Context) {
    use std::sync::Mutex;
    struct IosImeDiag {
        last_focused: Option<eframe::egui::Id>,
        last_ime_open: bool,
        last_shown_at: Option<std::time::Instant>,
    }
    static IOS_DIAG: Mutex<IosImeDiag> = Mutex::new(IosImeDiag {
        last_focused: None,
        last_ime_open: false,
        last_shown_at: None,
    });
    let ime_h = rustudio_core::ios_ffi::ime_height_dp();
    let ime_open = ime_h > 40.0;
    let focused = ctx.memory(|m| m.focused());
    let o_ime = ctx.output(|o| o.ime.is_some());
    let te_foc = ctx.text_edit_focused();
    let Ok(mut st) = IOS_DIAG.lock() else { return };
    if ime_open != st.last_ime_open {
        let ms = st.last_shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "ime_h open={}->{ime_open} h={ime_h:.0} foc={focused:?} o_ime={o_ime} te_foc={te_foc} since_ms={ms}",
                st.last_ime_open,
            ),
        );
        st.last_ime_open = ime_open;
    }
    if focused != st.last_focused {
        if let Some(prev) = st.last_focused {
            if focused.is_none() && (ime_open || st.last_shown_at.is_some_and(|t| t.elapsed().as_secs() < 5)) {
                let (any_click, any_press, esc, enter, touches, ptr) = ctx.input(|i| {
                    (
                        i.pointer.any_click(),
                        i.pointer.any_pressed(),
                        i.key_pressed(eframe::egui::Key::Escape),
                        i.key_pressed(eframe::egui::Key::Enter),
                        i.any_touches(),
                        i.pointer.interact_pos().or(i.pointer.latest_pos()),
                    )
                });
                let lift = ctx
                    .data(|d| d.get_temp::<f32>(eframe::egui::Id::new("ios_keyboard_lift")))
                    .unwrap_or(0.0);
                let prev_rect = ctx.read_response(prev).map(|r| r.rect);
                let ms = st.last_shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
                rustudio_core::android_telemetry::push(
                    "ime",
                    &format!(
                        "focus_drop prev={prev:?} h={ime_h:.0} since_ms={ms} o_ime={o_ime} te_foc={te_foc} clk={any_click} prs={any_press} esc={esc} ent={enter} tch={touches} lift={lift:.1} ptr={ptr:?} rect={prev_rect:?}"
                    ),
                );
            }
        }
        if focused.is_some() && (o_ime || te_foc) {
            st.last_shown_at = Some(std::time::Instant::now());
        }
        st.last_focused = focused;
    }
}

/// Edge-triggered, debounced Android soft-keyboard controller backed by
/// `RustudioActivity`'s `ImeBridgeView`. Shares state with `show_keyboard_now`
/// and `hide_keyboard_now` so manual show/hide calls never desync debounce
/// tracking, and syncs user-initiated keyboard dismissal back to egui focus.
#[cfg(target_os = "android")]
pub fn sync_android_keyboard(ctx: &eframe::egui::Context) {
    let focused = ctx.memory(|m| m.focused());
    let focused_is_readonly_select =
        focused == Some(eframe::egui::Id::new(crate::assistant::ui::ASSISTANT_SELECT_EDIT_ID));
    let script_ime_suppressed = ctx.data(|d| {
        d.get_temp::<u64>(eframe::egui::Id::new(
            crate::script_editor::SCRIPT_IME_SUPPRESSED_FRAME_KEY,
        ))
    }) == Some(ctx.cumulative_frame_nr());
    let o_ime = ctx.output(|o| o.ime.is_some());
    let te_foc = ctx.text_edit_focused();
    let wants_ime = !focused_is_readonly_select && !script_ime_suppressed && (o_ime || te_foc);
    // Poll IME inset height so external dismissals (e.g. Android back/chevron
    // on Start Page or floating windows) always latch `inputBlurred`.
    let ime_h = rustudio_core::android_ffi::ime_height_dp();
    let ime_open = ime_h > 40.0;
    let ffi_blurred = rustudio_core::android_ffi::take_input_blurred();

    let Ok(mut st) = android_ime_state::STATE.lock() else { return };
    let since_show_ms = st.shown_at.map(|t| t.elapsed().as_millis()).unwrap_or(0);
    if ime_open != st.last_ime_open {
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "ime_h open={}->{ime_open} h={ime_h:.0} shown={} foc={focused:?} o_ime={o_ime} te_foc={te_foc} since_ms={since_show_ms}",
                st.last_ime_open, st.shown,
            ),
        );
        st.last_ime_open = ime_open;
    }
    let blurred = ffi_blurred || std::mem::take(&mut st.pending_blur);
    if blurred {
        let applied = st.shown
            && st.shown_at.is_none_or(|t| t.elapsed() > std::time::Duration::from_millis(450));
        rustudio_core::android_telemetry::push(
            "ime",
            &format!(
                "blur applied={applied} h={ime_h:.0} since_ms={since_show_ms} shown={} foc={focused:?}",
                st.shown,
            ),
        );
        if applied {
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.just_shown_now = false;
            st.logged_focus_drop = false;
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            return;
        }
    }

    if wants_ime {
        st.hide_since = None;
        st.logged_focus_drop = false;
        let just_shown = std::mem::take(&mut st.just_shown_now);
        if !st.shown {
            st.shown = true;
            st.shown_at = Some(std::time::Instant::now());
            st.last_focused = focused;
            rustudio_core::android_telemetry::push(
                "ime",
                &format!("show foc={focused:?} h={ime_h:.0} o_ime={o_ime} te_foc={te_foc}"),
            );
            rustudio_core::android_ffi::show_keyboard();
        } else if just_shown {
            // `show_keyboard_now()` already opened the keyboard earlier this frame;
            // adopt `focused` without issuing a duplicate `showKeyboard()` call.
            st.last_focused = focused;
        } else if focused != st.last_focused {
            // Focus switched directly between two text inputs while the soft
            // keyboard remained open: restart the IME session so stale
            // composing text from the old widget cannot backspace into the new.
            let prev = st.last_focused;
            st.last_focused = focused;
            rustudio_core::android_telemetry::push(
                "ime",
                &format!("restart prev={prev:?} next={focused:?} h={ime_h:.0} since_ms={since_show_ms}"),
            );
            rustudio_core::android_ffi::show_keyboard();
        }
        // Keep draining `ImeBridgeView` commits promptly even on static screens (e.g. Start Page).
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    } else if st.shown {
        st.just_shown_now = false;
        if !st.logged_focus_drop {
            st.logged_focus_drop = true;
            let (any_click, any_press, esc, enter, touches, ptr) = ctx.input(|i| {
                (
                    i.pointer.any_click(),
                    i.pointer.any_pressed(),
                    i.key_pressed(eframe::egui::Key::Escape),
                    i.key_pressed(eframe::egui::Key::Enter),
                    i.any_touches(),
                    i.pointer.interact_pos().or(i.pointer.latest_pos()),
                )
            });
            let lift = ctx
                .data(|d| d.get_temp::<f32>(eframe::egui::Id::new("ios_keyboard_lift")))
                .unwrap_or(0.0);
            let prev = st.last_focused;
            let prev_rect = prev.and_then(|id| ctx.read_response(id)).map(|r| r.rect);
            rustudio_core::android_telemetry::push(
                "ime",
                &format!(
                    "focus_drop prev={prev:?} cur={focused:?} h={ime_h:.0} since_ms={since_show_ms} o_ime={o_ime} te_foc={te_foc} clk={any_click} prs={any_press} esc={esc} ent={enter} tch={touches} lift={lift:.1} ptr={ptr:?} rect={prev_rect:?}"
                ),
            );
        }
        let now = std::time::Instant::now();
        let since = *st.hide_since.get_or_insert(now);
        if now.duration_since(since) >= std::time::Duration::from_millis(180) {
            rustudio_core::android_telemetry::push(
                "ime",
                &format!(
                    "hide reason=debounce prev={:?} h={ime_h:.0} since_ms={since_show_ms}",
                    st.last_focused,
                ),
            );
            st.shown = false;
            st.shown_at = None;
            st.hide_since = None;
            st.last_focused = None;
            st.logged_focus_drop = false;
            rustudio_core::android_ffi::hide_keyboard();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
    }
}

pub fn keep_keyboard_alive() {
    #[cfg(target_os = "android")]
    {
        rustudio_core::android_ffi::reset_ime_composition();
    }
}
pub fn show_keyboard_now() {
    #[cfg(target_os = "ios")]
    {
        rustudio_core::android_telemetry::push("ime", "show_now ios");
        rustudio_core::ios_ffi::show_keyboard();
    }
    #[cfg(target_os = "android")]
    {
        android_ime_state::note_shown();
        rustudio_core::android_telemetry::push("ime", "show_now android");
        rustudio_core::android_ffi::show_keyboard();
    }
}
pub fn hide_keyboard_now() {
    #[cfg(target_os = "ios")]
    {
        rustudio_core::android_telemetry::push("ime", "hide_now ios");
        rustudio_core::ios_ffi::hide_keyboard();
    }
    #[cfg(target_os = "android")]
    {
        android_ime_state::note_hidden();
        rustudio_core::android_telemetry::push("ime", "hide_now android");
        rustudio_core::android_ffi::hide_keyboard();
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Some(doc) = win.document() {
                if let Some(el) = doc.active_element() {
                    let tag = el.tag_name();
                    let is_text_input = tag.eq_ignore_ascii_case("INPUT")
                        || tag.eq_ignore_ascii_case("TEXTAREA")
                        || wasm_bindgen::JsCast::dyn_ref::<web_sys::HtmlElement>(&el)
                            .is_some_and(|h| h.is_content_editable());
                    if is_text_input {
                        if let Ok(html) = wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(el) {
                            let _ = html.blur();
                        }
                    }
                }
            }
        }
    }
}
pub fn push_ime_text(_text: String) {}

/// Hides or restores the platform's native keyboard accessory bar (iOS
/// `inputAccessoryView` / iPadOS `inputAssistantItem`) when Rustudio renders
/// its own script-editor toolbar directly above the keyboard.
pub fn set_native_keyboard_accessory_hidden(hidden: bool) {
    let prev = NATIVE_KEYBOARD_ACCESSORY_HIDDEN.swap(hidden, Ordering::Relaxed);
    if prev != hidden {
        #[cfg(target_os = "ios")]
        rustudio_core::ios_ffi::set_keyboard_accessory_hidden(hidden);
    }
}

/// Publishes canvas-CSS-pixel rectangles `[x0, y0, x1, y1]` for text-editable
/// Roblox GUI objects (`single_tap`: `TextBox` / active inline edit;
/// `double_tap`: Edit-mode `TextLabel` / `TextButton`) so mobile web browsers
/// (especially iOS / iPadOS Safari) can synchronously focus `eframe`'s hidden
/// `text_agent` `<input>` inside `touchend` even on fast taps or release-triggered
/// clicks. Cached so JS is only touched when the rectangles change.
pub fn sync_web_text_rects(single_tap: &[[f32; 4]], double_tap: &[[f32; 4]]) {
    #[cfg(target_arch = "wasm32")]
    {
        use std::cell::RefCell;
        thread_local! {
            static LAST: RefCell<(Vec<[u32; 4]>, Vec<[u32; 4]>)> = const { RefCell::new((Vec::new(), Vec::new())) };
        }
        let quant = |rects: &[[f32; 4]]| -> Vec<[u32; 4]> {
            rects
                .iter()
                .map(|r| r.map(|v| (v.round().clamp(-32768.0, 32768.0) as i32) as u32))
                .collect()
        };
        let q_single = quant(single_tap);
        let q_double = quant(double_tap);
        let changed = LAST.with(|cell| {
            let mut prev = cell.borrow_mut();
            if prev.0 == q_single && prev.1 == q_double {
                false
            } else {
                prev.0 = q_single;
                prev.1 = q_double;
                true
            }
        });
        if !changed {
            return;
        }
        if let Some(win) = web_sys::window() {
            let to_js = |rects: &[[f32; 4]]| -> js_sys::Array {
                let arr = js_sys::Array::new_with_length((rects.len() * 4) as u32);
                for (i, r) in rects.iter().enumerate() {
                    let base = (i * 4) as u32;
                    arr.set(base, wasm_bindgen::JsValue::from_f64(r[0] as f64));
                    arr.set(base + 1, wasm_bindgen::JsValue::from_f64(r[1] as f64));
                    arr.set(base + 2, wasm_bindgen::JsValue::from_f64(r[2] as f64));
                    arr.set(base + 3, wasm_bindgen::JsValue::from_f64(r[3] as f64));
                }
                arr
            };
            let _ = js_sys::Reflect::set(&win, &"__rswTextRects".into(), &to_js(single_tap));
            let _ = js_sys::Reflect::set(&win, &"__rswDoubleTapTextRects".into(), &to_js(double_tap));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = (single_tap, double_tap);
}

pub fn set_orientation(mode: u8) {
    let clamped = mode.min(3);
    ORIENTATION_MODE.store(clamped, Ordering::Relaxed);
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::set_orientation(clamped);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::set_orientation(clamped);
}

pub fn orientation_mode() -> u8 {
    ORIENTATION_MODE.load(Ordering::Relaxed)
}

pub fn orientation_label(mode: u8) -> &'static str {
    match mode {
        1 => "Landscape",
        2 => "Portrait",
        3 => "Locked",
        _ => "Auto",
    }
}

pub fn set_haptics_enabled(enabled: bool) {
    HAPTICS_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn haptics_enabled() -> bool {
    HAPTICS_ENABLED.load(Ordering::Relaxed)
}

pub fn haptic(kind: HapticKind) {
    if !HAPTICS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(target_os = "ios")]
    {
        rustudio_core::ios_ffi::haptic(kind as u8);
    }
    #[cfg(target_os = "android")]
    {
        rustudio_core::android_ffi::haptic(kind as u8);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswHaptic".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    let _ = func.call1(&wasm_bindgen::JsValue::NULL, &wasm_bindgen::JsValue::from(kind as u32));
                }
            }
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let _ = kind;
}

pub fn clipboard_set(text: &str) {
    if let Ok(mut g) = LAST_CLIPBOARD.lock() {
        *g = text.to_string();
    }
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::clipboard_set(text);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::clipboard_set(text);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswCopyText".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    let _ = func.call1(&wasm_bindgen::JsValue::NULL, &wasm_bindgen::JsValue::from_str(text));
                }
            }
        }
    }
}

/// Non-blocking check for whether Paste actions should appear enabled.
/// Never invokes interactive browser prompts (`window.prompt`) on `wasm32`,
/// and never blocks `android_main` on a UI-thread `CountDownLatch` or triggers
/// Android 12+ clipboard-access toasts on Android.
pub fn has_clipboard_text() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        // On Web, reading the system clipboard synchronously is impossible
        // without opening a modal `window.prompt`; keep Paste buttons enabled
        // so only an explicit user Paste click triggers `__rswPromptPaste`.
        return true;
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::has_clipboard_text()
            || LAST_CLIPBOARD.lock().ok().is_some_and(|s| !s.is_empty());
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    {
        clipboard_get().is_some()
    }
}

pub fn clipboard_get() -> Option<String> {
    #[cfg(target_os = "ios")]
    if let Some(s) = rustudio_core::ios_ffi::clipboard_get() {
        if let Ok(mut g) = LAST_CLIPBOARD.lock() {
            *g = s.clone();
        }
        return Some(s);
    }
    #[cfg(target_os = "android")]
    if let Some(s) = rustudio_core::android_ffi::clipboard_get() {
        if let Ok(mut g) = LAST_CLIPBOARD.lock() {
            *g = s.clone();
        }
        return Some(s);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswPromptPaste".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        if let Some(s) = v.as_string() {
                            if !s.trim().is_empty() {
                                return Some(s);
                            }
                        }
                    }
                }
            }
        }
    }
    LAST_CLIPBOARD.lock().ok().filter(|s| !s.is_empty()).map(|s| s.clone())
}

pub fn share_text(title: &str, text: &str) -> bool {
    clipboard_set(text);
    #[cfg(target_os = "ios")]
    {
        return rustudio_core::ios_ffi::share_text(title, text);
    }
    #[cfg(target_os = "android")]
    {
        return rustudio_core::android_ffi::share_text(title, text);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswShareText".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call2(
                        &wasm_bindgen::JsValue::NULL,
                        &wasm_bindgen::JsValue::from_str(title),
                        &wasm_bindgen::JsValue::from_str(text),
                    ) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    let _ = (title, text);
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    false
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "ios")]
    rustudio_core::ios_ffi::open_url(url);
    #[cfg(target_os = "android")]
    rustudio_core::android_ffi::open_url(url);
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            let _ = win.open_with_url_and_target(url, "_blank");
        }
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        let _ = url;
    }
}

/// Persists the customizable Mobile UI layout in `localStorage` on web, or disk on native.
pub fn save_mobile_layout(layout: &rustudio_core::mobile_layout::MobileLayoutConfig) {
    #[cfg(target_arch = "wasm32")]
    {
        if let Ok(json) = layout.to_json_pretty() {
            if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
                let _ = storage.set_item("rustudio_mobile_layout_v1", &json);
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        layout.save_to_disk();
    }
}

/// Loads the saved customizable Mobile UI layout from `localStorage` on web, or disk on native.
pub fn load_mobile_layout() -> rustudio_core::mobile_layout::MobileLayoutConfig {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(storage) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
            if let Ok(Some(raw)) = storage.get_item("rustudio_mobile_layout_v1") {
                let saved_version = serde_json::from_str::<serde_json::Value>(&raw)
                    .ok()
                    .and_then(|v| v.get("version")?.as_u64())
                    .unwrap_or(1) as u32;
                if let Ok(mut prev) = rustudio_core::mobile_layout::MobileLayoutConfig::decode_import(&raw) {
                    if prev.layout.migrate_saved(saved_version) {
                        save_mobile_layout(&prev.layout);
                    }
                    return prev.layout;
                }
            }
        }
        return rustudio_core::mobile_layout::MobileLayoutConfig::default_ergonomic();
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        rustudio_core::mobile_layout::MobileLayoutConfig::load_or_default()
    }
}

/// Detects whether the current browser is a touch-primary phone/tablet with no
/// fine mouse pointer (ignores `?mobile=0` UI layout overrides).
pub fn is_touch_browser() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(win) = web_sys::window() {
            if let Ok(fn_val) = js_sys::Reflect::get(&win, &"__rswIsMobile".into()) {
                if let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(fn_val) {
                    if let Ok(v) = func.call0(&wasm_bindgen::JsValue::NULL) {
                        return v.as_bool().unwrap_or(false);
                    }
                }
            }
        }
    }
    false
}

#[cfg(target_arch = "wasm32")]
pub fn web_layout_override() -> Option<bool> {
    let search = web_sys::window()?.location().search().ok()?;
    search.trim_start_matches('?').split('&').find_map(|p| match p {
        "mobile=1" | "mobile=true" => Some(true),
        "mobile=0" | "mobile=false" => Some(false),
        _ => None,
    })
}

/// Detects whether the current browser should default to Mobile UI (a touch
/// phone, or explicitly requested via `?mobile=1` / suppressed via `?mobile=0`).
/// iPads and >=600dp Android tablets default to Desktop Studio layout while
/// keeping `is_touch_browser() == true`.
pub fn detect_mobile_browser() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(forced) = web_layout_override() {
            return forced;
        }
        if let Some(win) = web_sys::window() {
            if !is_touch_browser() {
                return false;
            }
            let nav = win.navigator();
            let ua = nav.user_agent().unwrap_or_default();
            let is_ipad = ua.contains("iPad")
                || (ua.contains("Macintosh") && nav.max_touch_points() > 1);
            if is_ipad {
                return false;
            }
            if ua.contains("Android") {
                let sw = js_sys::Reflect::get(&win, &"screen".into())
                    .ok()
                    .and_then(|s| {
                        let w = js_sys::Reflect::get(&s, &"width".into()).ok()?.as_f64()? as f32;
                        let h = js_sys::Reflect::get(&s, &"height".into()).ok()?.as_f64()? as f32;
                        (w > 0.0 && h > 0.0).then(|| w.min(h))
                    })
                    .unwrap_or_else(|| {
                        let w = win.inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        let h = win.inner_height().ok().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                        w.min(h)
                    });
                if rustudio_core::rustudio_settings::android_prefers_desktop_ui(sw) {
                    return false;
                }
            }
            return true;
        }
    }
    is_touch_browser()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_insets_for_zoom_compensates_for_ui_scale() {
        // A 40dp left camera cutout at 0.8x UI zoom spans 50 egui logical pts.
        let scaled = scale_insets_for_zoom([40.0, 0.0, 0.0, 16.0], 0.8);
        assert!((scaled[0] - 50.0).abs() < 1e-4);
        assert_eq!(scaled[1], 0.0);
        assert_eq!(scaled[2], 0.0);
        assert!((scaled[3] - 20.0).abs() < 1e-4);

        // Zoom clamped below 0.5 and invalid/negative values handled safely.
        let clamped = scale_insets_for_zoom([30.0, -5.0, f32::NAN, 10.0], 0.1);
        assert!((clamped[0] - 60.0).abs() < 1e-4);
        assert_eq!(clamped[1], 0.0);
        assert_eq!(clamped[2], 0.0);
        assert!((clamped[3] - 20.0).abs() < 1e-4);

        let nan_zoom = scale_insets_for_zoom([24.0, 12.0, 0.0, 0.0], f32::NAN);
        assert_eq!(nan_zoom, [24.0, 12.0, 0.0, 0.0]);
    }

    #[test]
    fn scale_ime_height_for_zoom_compensates_for_mobile_ui_scale() {
        // iPhone default zoom is 0.85: a 370pt keyboard + toolbar occupies
        // ~435.3 egui logical points.
        let scaled = scale_ime_height_for_zoom(370.0, 0.85);
        assert!((scaled - (370.0 / 0.85)).abs() < 1e-3);

        // Zoom below 0.5 clamps to 0.5; invalid inputs return 0.
        assert!((scale_ime_height_for_zoom(300.0, 0.1) - 600.0).abs() < 1e-4);
        assert_eq!(scale_ime_height_for_zoom(-10.0, 0.85), 0.0);
        assert_eq!(scale_ime_height_for_zoom(f32::NAN, 0.85), 0.0);
        assert_eq!(scale_ime_height_for_zoom(240.0, f32::NAN), 240.0);
    }

    #[test]
    fn inset_rect_shrinks_and_clamps_non_empty() {
        let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(800.0, 400.0));
        let safe = inset_rect(full, [48.0, 24.0, 12.0, 16.0]);
        assert_eq!(safe.min, egui::pos2(48.0, 24.0));
        assert_eq!(safe.max, egui::pos2(788.0, 384.0));

        // Zero insets preserve the exact rect.
        assert_eq!(inset_rect(full, [0.0; 4]), full);

        // Extreme insets still keep a valid positive rect inside `full`.
        let tiny = inset_rect(full, [999.0, 999.0, 999.0, 999.0]);
        assert!(tiny.is_positive());
        assert!(full.contains_rect(tiny));
    }
}
