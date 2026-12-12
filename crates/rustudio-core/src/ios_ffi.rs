//! FFI bindings to the native Swift/UIKit bridge (`tools/ios/Sources/IosBridge.swift`).
//!
//! Only compiled for `target_os = "ios"`. The companion Swift file exports
//! `@_cdecl("rustudio_ios_*")` symbols linked into the iOS app bundle.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::PathBuf;

unsafe extern "C" {
    fn rustudio_ios_free_str(ptr: *mut c_char);

    fn rustudio_ios_safe_insets(out_ltrb: *mut f32);
    fn rustudio_ios_ime_height() -> f32;
    fn rustudio_ios_take_input_blurred() -> bool;
    fn rustudio_ios_show_keyboard();
    fn rustudio_ios_hide_keyboard();
    fn rustudio_ios_set_keyboard_accessory_hidden(hidden: bool);
    fn rustudio_ios_set_orientation(mode: u8);
    fn rustudio_ios_haptic(kind: u8);

    fn rustudio_ios_clipboard_set(text: *const c_char);
    fn rustudio_ios_clipboard_get() -> *mut c_char;
    fn rustudio_ios_share_text(title: *const c_char, text: *const c_char) -> bool;
    fn rustudio_ios_open_url(url: *const c_char);

    fn rustudio_ios_low_memory() -> bool;
    fn rustudio_ios_memory_stats(out_footprint_mb: *mut u64, out_avail_mb: *mut u64);
    fn rustudio_ios_memory_breakdown(
        out_heap_used_mb: *mut u64,
        out_heap_alloc_mb: *mut u64,
        out_metal_mb: *mut u64,
    );
    fn rustudio_ios_take_pending_open_url() -> *mut c_char;

    /// Presents `UIDocumentPickerViewController` on the main queue and blocks
    /// the calling worker thread until the user selects or cancels.
    ///
    /// - `mode`: 0 = pick single file, 1 = pick multiple files, 2 = pick folder,
    ///   3 = save file (picks destination folder / filename in Documents or Files).
    /// - `extensions_csv`: comma-separated file extensions (e.g. `"rbxl,rbxlx"`), or empty.
    /// Returns a newly allocated UTF-8 string (newline-separated paths) or null on cancel.
    fn rustudio_ios_file_dialog(
        mode: u8,
        title: *const c_char,
        default_name: *const c_char,
        extensions_csv: *const c_char,
    ) -> *mut c_char;

    fn rustudio_ios_alert(title: *const c_char, body: *const c_char);
    fn rustudio_ios_fallback_fonts() -> *mut c_char;
    fn rustudio_ios_is_ipad() -> bool;
    fn rustudio_ios_has_hardware_keyboard() -> bool;
    fn rustudio_ios_modifier_flags() -> u32;
    fn rustudio_ios_pop_input_event() -> *mut c_char;
    fn rustudio_ios_set_mouse_callback(cb: extern "C" fn(i32, i32, f32, f32, f32, f32));
    fn rustudio_ios_set_mouse_lock(enabled: bool);
    fn rustudio_ios_set_input_wake_cb(cb: Option<extern "C" fn()>);
    fn rustudio_ios_set_objc_exception_cb(
        cb: Option<extern "C" fn(*const c_char, *const c_char, *const c_char)>,
    );
}

fn take_owned_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Swift allocated `ptr` with `strdup`, valid until `rustudio_ios_free_str`.
    let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
    unsafe { rustudio_ios_free_str(ptr) };
    (!s.is_empty()).then_some(s)
}

fn to_cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap())
}

pub fn safe_insets_dp() -> [f32; 4] {
    let mut out = [0.0f32; 4];
    unsafe { rustudio_ios_safe_insets(out.as_mut_ptr()) };
    out
}

pub fn ime_height_dp() -> f32 {
    unsafe { rustudio_ios_ime_height().max(0.0) }
}

pub fn take_input_blurred() -> bool {
    unsafe { rustudio_ios_take_input_blurred() }
}

pub fn show_keyboard() {
    unsafe { rustudio_ios_show_keyboard() };
}

pub fn hide_keyboard() {
    unsafe { rustudio_ios_hide_keyboard() };
}

pub fn set_keyboard_accessory_hidden(hidden: bool) {
    unsafe { rustudio_ios_set_keyboard_accessory_hidden(hidden) };
}

pub fn set_orientation(mode: u8) {
    unsafe { rustudio_ios_set_orientation(mode) };
}

pub fn haptic(kind: u8) {
    unsafe { rustudio_ios_haptic(kind) };
}

pub fn clipboard_set(text: &str) {
    let c = to_cstring(text);
    unsafe { rustudio_ios_clipboard_set(c.as_ptr()) };
}

pub fn clipboard_get() -> Option<String> {
    take_owned_string(unsafe { rustudio_ios_clipboard_get() })
}

pub fn share_text(title: &str, text: &str) -> bool {
    let t = to_cstring(title);
    let b = to_cstring(text);
    unsafe { rustudio_ios_share_text(t.as_ptr(), b.as_ptr()) }
}

pub fn open_url(url: &str) {
    let u = to_cstring(url);
    unsafe { rustudio_ios_open_url(u.as_ptr()) };
}

pub fn low_memory() -> bool {
    unsafe { rustudio_ios_low_memory() }
}

pub fn memory_stats_mb() -> (u64, u64) {
    let mut used = 0u64;
    let mut avail = 0u64;
    unsafe { rustudio_ios_memory_stats(&mut used, &mut avail) };
    (used, avail)
}

pub fn memory_breakdown_mb() -> (u64, u64, u64) {
    let mut heap_used = 0u64;
    let mut heap_alloc = 0u64;
    let mut metal = 0u64;
    unsafe { rustudio_ios_memory_breakdown(&mut heap_used, &mut heap_alloc, &mut metal) };
    (heap_used, heap_alloc, metal)
}

pub fn take_pending_open_url() -> Option<PathBuf> {
    take_owned_string(unsafe { rustudio_ios_take_pending_open_url() }).map(PathBuf::from)
}

pub fn file_dialog(
    mode: u8,
    title: &str,
    default_name: &str,
    extensions_csv: &str,
) -> Vec<PathBuf> {
    let t = to_cstring(title);
    let n = to_cstring(default_name);
    let e = to_cstring(extensions_csv);
    let Some(raw) = take_owned_string(unsafe {
        rustudio_ios_file_dialog(mode, t.as_ptr(), n.as_ptr(), e.as_ptr())
    }) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

pub fn alert(title: &str, body: &str) {
    let t = to_cstring(title);
    let b = to_cstring(body);
    unsafe { rustudio_ios_alert(t.as_ptr(), b.as_ptr()) };
}

pub fn fallback_font_files() -> Vec<String> {
    let Some(raw) = take_owned_string(unsafe { rustudio_ios_fallback_fonts() }) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// True when running on an iPad (`UIDevice.current.userInterfaceIdiom == .pad`).
pub fn is_ipad() -> bool {
    static IS_IPAD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS_IPAD.get_or_init(|| unsafe { rustudio_ios_is_ipad() })
}

/// True when a hardware keyboard is connected (`GCKeyboard.coalesced != nil`)
/// or has delivered a physical key press during this session.
pub fn has_hardware_keyboard() -> bool {
    unsafe { rustudio_ios_has_hardware_keyboard() }
}

/// Live hardware keyboard modifier bitmask:
/// bit 0 = Shift, bit 1 = Control, bit 2 = Alt/Option, bit 3 = Command.
pub fn modifier_flags() -> u32 {
    unsafe { rustudio_ios_modifier_flags() }
}

/// Drains queued hardware keyboard, `UITextInput` (text/backspace/floating cursor),
/// and UIKit edit-action events from `IosBridge.swift`.
pub fn take_input_events() -> Vec<String> {
    let mut out = Vec::new();
    for _ in 0..256 {
        let Some(ev) = take_owned_string(unsafe { rustudio_ios_pop_input_event() }) else {
            break;
        };
        out.push(ev);
    }
    out
}

/// Install the native pointer packet sink. The Swift bridge runs it on the main queue.
pub fn set_mouse_callback(cb: extern "C" fn(i32, i32, f32, f32, f32, f32)) {
    unsafe { rustudio_ios_set_mouse_callback(cb) };
}

/// A request, not a guarantee: UIKit can decline lock while multitasking.
pub fn set_mouse_lock(enabled: bool) {
    unsafe { rustudio_ios_set_mouse_lock(enabled) };
}

static INPUT_WAKE: std::sync::RwLock<Option<Box<dyn Fn() + Send + Sync>>> =
    std::sync::RwLock::new(None);

extern "C" fn ios_input_wake_trampoline() {
    if let Ok(guard) = INPUT_WAKE.read() {
        if let Some(cb) = guard.as_ref() {
            cb();
        }
    }
}

/// Registers a callback invoked by `IosBridge.swift` whenever hardware keyboard,
/// `UITextInput` (text/backspace/floating cursor), or UIKit edit-action events
/// are enqueued, waking an idle winit/egui loop.
pub fn set_input_wake_callback(cb: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut guard) = INPUT_WAKE.write() {
        *guard = Some(Box::new(cb));
    }
    unsafe { rustudio_ios_set_input_wake_cb(Some(ios_input_wake_trampoline)) };
}

/// Registers a callback invoked by `IosBridge.swift`'s `NSSetUncaughtExceptionHandler`
/// before Objective-C aborts the process.
pub fn set_objc_exception_callback(
    cb: extern "C" fn(*const c_char, *const c_char, *const c_char),
) {
    unsafe { rustudio_ios_set_objc_exception_cb(Some(cb)) };
}
