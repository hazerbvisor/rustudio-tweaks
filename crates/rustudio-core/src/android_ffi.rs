//! JNI bridge to the Android host activity (`io.github.rippelz.rustudio.RustudioActivity`).
//!
//! Only compiled for `target_os = "android"`. Initialized once in
//! `crates/rustudio-android/src/lib.rs` (`android_main`) with the JVM and
//! Activity pointers from `android_activity::AndroidApp`.

use std::ffi::{c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use jni_sys::{jclass, jfloatArray, jint, jobject, jstring, JNIEnv, JavaVM, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6};

struct AndroidRuntime {
    vm: *mut JavaVM,
    activity: jobject,
    /// Cached global reference to `RustudioActivity`'s `jclass` so JNI calls
    /// never repeat `GetObjectClass` + `DeleteLocalRef`.
    class: jclass,
    files_dir: PathBuf,
    cache_dir: PathBuf,
    resource_dir: PathBuf,
}

impl Drop for AndroidRuntime {
    fn drop(&mut self) {
        if !self.vm.is_null() {
            unsafe {
                let _ = with_env_raw(self.vm, |env| {
                    if let Some(del) = (**env).DeleteGlobalRef {
                        if !self.activity.is_null() {
                            del(env, self.activity);
                        }
                        if !self.class.is_null() {
                            del(env, self.class as jobject);
                        }
                    }
                    clear_exc(env);
                });
            }
        }
    }
}

// SAFETY: `JavaVM` is process-global and thread-safe; `activity` and `class`
// are JNI global references valid for the lifetime of the activity.
unsafe impl Send for AndroidRuntime {}
unsafe impl Sync for AndroidRuntime {}

static RUNTIME: RwLock<Option<Arc<AndroidRuntime>>> = RwLock::new(None);
static SMALLEST_WIDTH_DP_BITS: AtomicU32 = AtomicU32::new(0);
static LOW_MEMORY: AtomicBool = AtomicBool::new(false);
/// Push-updated from `RustudioActivity`'s `OnApplyWindowInsetsListener` /
/// `OnGlobalLayoutListener` (and seeded on `init`/`resumed`) so per-frame
/// inset/IME queries are pure atomic loads with zero JNI overhead.
static SAFE_INSETS_DP_BITS: [AtomicU32; 4] = [
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
    AtomicU32::new(0),
];
static IME_HEIGHT_DP_BITS: AtomicU32 = AtomicU32::new(0);
static INPUT_BLURRED: AtomicBool = AtomicBool::new(false);
static HAS_IME_EVENTS: AtomicBool = AtomicBool::new(false);
static HAS_PENDING_OPEN: AtomicBool = AtomicBool::new(true);
static HAS_HARDWARE_KEYBOARD: AtomicBool = AtomicBool::new(false);
static HARDWARE_KEYBOARD_CHECKED: AtomicBool = AtomicBool::new(false);
static HAS_CLIPBOARD_TEXT: AtomicBool = AtomicBool::new(false);

/// Initializes (or re-initializes on Activity recreation) the Android runtime
/// bridge from `android_main`.
///
/// # Safety
/// `vm` must be a valid `*mut JavaVM` and `activity` must be a valid JNI object
/// reference (local or global) to `RustudioActivity`.
pub unsafe fn init(
    vm: *mut c_void,
    activity: *mut c_void,
    files_dir: PathBuf,
    cache_dir: PathBuf,
    resource_dir: PathBuf,
) {
    if vm.is_null() || activity.is_null() {
        return;
    }
    let vm_ptr = vm as *mut JavaVM;
    let (global_activity, global_class) = with_env_raw(vm_ptr, |env| {
        let (Some(new_global), Some(get_class)) = ((**env).NewGlobalRef, (**env).GetObjectClass) else {
            return (std::ptr::null_mut(), std::ptr::null_mut());
        };
        let g_act = new_global(env, activity as jobject);
        if clear_exc(env) || g_act.is_null() {
            return (std::ptr::null_mut(), std::ptr::null_mut());
        }
        let local_cls = get_class(env, g_act);
        if clear_exc(env) || local_cls.is_null() {
            if let Some(del) = (**env).DeleteGlobalRef {
                del(env, g_act);
            }
            return (std::ptr::null_mut(), std::ptr::null_mut());
        }
        let g_cls = new_global(env, local_cls as jobject) as jclass;
        delete_local_ref(env, local_cls as jobject);
        if clear_exc(env) || g_cls.is_null() {
            if let Some(del) = (**env).DeleteGlobalRef {
                del(env, g_act);
            }
            return (std::ptr::null_mut(), std::ptr::null_mut());
        }
        (g_act, g_cls)
    })
    .unwrap_or((std::ptr::null_mut(), std::ptr::null_mut()));

    if global_activity.is_null() || global_class.is_null() {
        return;
    }
    let prev = RUNTIME.write().ok().and_then(|mut slot| {
        slot.replace(Arc::new(AndroidRuntime {
            vm: vm_ptr,
            activity: global_activity,
            class: global_class,
            files_dir,
            cache_dir,
            resource_dir,
        }))
    });
    SMALLEST_WIDTH_DP_BITS.store(0, Ordering::Relaxed);
    HAS_PENDING_OPEN.store(true, Ordering::Release);
    HARDWARE_KEYBOARD_CHECKED.store(false, Ordering::Release);
    drop(prev);
    refresh_window_metrics();
}

pub fn files_dir() -> Option<PathBuf> {
    RUNTIME.read().ok().and_then(|g| g.as_ref().map(|r| r.files_dir.clone()))
}

pub fn cache_dir() -> Option<PathBuf> {
    RUNTIME.read().ok().and_then(|g| g.as_ref().map(|r| r.cache_dir.clone()))
}

pub fn resource_dir() -> Option<PathBuf> {
    RUNTIME.read().ok().and_then(|g| g.as_ref().map(|r| r.resource_dir.clone()))
}

pub fn set_low_memory(low: bool) {
    LOW_MEMORY.store(low, Ordering::Relaxed);
}

unsafe fn clear_exc(env: *mut JNIEnv) -> bool {
    let Some(check) = (**env).ExceptionCheck else {
        return false;
    };
    if check(env) != 0 {
        if let Some(clear) = (**env).ExceptionClear {
            clear(env);
        }
        true
    } else {
        false
    }
}

unsafe fn delete_local_ref(env: *mut JNIEnv, obj: jobject) {
    if !obj.is_null() {
        if let Some(del) = (**env).DeleteLocalRef {
            del(env, obj);
        }
    }
}

unsafe fn with_env_raw<R>(vm: *mut JavaVM, f: impl FnOnce(*mut JNIEnv) -> R) -> Option<R> {
    if vm.is_null() {
        return None;
    }
    let mut env: *mut JNIEnv = std::ptr::null_mut();
    let get_env = (**vm).GetEnv?;
    let status = get_env(vm, (&mut env as *mut *mut JNIEnv).cast(), JNI_VERSION_1_6 as jint);
    let mut attached = false;
    if status == JNI_EDETACHED {
        let attach = (**vm).AttachCurrentThread?;
        if attach(vm, (&mut env as *mut *mut JNIEnv).cast(), std::ptr::null_mut()) != JNI_OK {
            return None;
        }
        attached = true;
    } else if status != JNI_OK {
        return None;
    }
    let out = f(env);
    if attached {
        if let Some(detach) = (**vm).DetachCurrentThread {
            let _ = detach(vm);
        }
    }
    Some(out)
}

fn with_activity<R>(f: impl FnOnce(*mut JNIEnv, jobject, jclass) -> R) -> Option<R> {
    let rt = RUNTIME.read().ok()?.as_ref().map(Arc::clone)?;
    unsafe { with_env_raw(rt.vm, |env| f(env, rt.activity, rt.class)) }
}

unsafe fn new_jstring(env: *mut JNIEnv, s: &str) -> jstring {
    let Some(f) = (**env).NewStringUTF else {
        return std::ptr::null_mut();
    };
    let c = CString::new(s.replace('\0', "")).unwrap_or_else(|_| CString::new("").unwrap());
    f(env, c.as_ptr())
}

unsafe fn take_jstring(env: *mut JNIEnv, js: jstring) -> Option<String> {
    if js.is_null() {
        return None;
    }
    let get_utf = (**env).GetStringUTFChars?;
    let rel_utf = (**env).ReleaseStringUTFChars?;
    let ptr = get_utf(env, js, std::ptr::null_mut());
    let out = if ptr.is_null() {
        None
    } else {
        let s = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        rel_utf(env, js, ptr);
        (!s.is_empty()).then_some(s)
    };
    delete_local_ref(env, js);
    out
}

fn call_void(method: &str) {
    let Ok(m) = CString::new(method) else { return };
    let sig = c"()V";
    let _ = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallVoidMethod) else {
            return;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return;
        }
        call(env, act, mid);
        clear_exc(env);
    });
}

fn call_void_int(method: &str, arg: i32) {
    let Ok(m) = CString::new(method) else { return };
    let sig = c"(I)V";
    let _ = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallVoidMethod) else {
            return;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return;
        }
        call(env, act, mid, arg as jint);
        clear_exc(env);
    });
}

fn call_void_str(method: &str, arg: &str) {
    let Ok(m) = CString::new(method) else { return };
    let sig = c"(Ljava/lang/String;)V";
    let _ = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallVoidMethod) else {
            return;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return;
        }
        let js = new_jstring(env, arg);
        if !js.is_null() {
            call(env, act, mid, js);
            clear_exc(env);
            delete_local_ref(env, js);
        }
    });
}

fn call_bool(method: &str) -> bool {
    let Ok(m) = CString::new(method) else { return false };
    let sig = c"()Z";
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallBooleanMethod) else {
            return false;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return false;
        }
        let v = call(env, act, mid);
        !clear_exc(env) && v != 0
    })
    .unwrap_or(false)
}

fn call_int(method: &str) -> i32 {
    let Ok(m) = CString::new(method) else { return 0 };
    let sig = c"()I";
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallIntMethod) else {
            return 0;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return 0;
        }
        let v = call(env, act, mid);
        if clear_exc(env) { 0 } else { v }
    })
    .unwrap_or(0)
}

fn call_float(method: &str) -> f32 {
    let Ok(m) = CString::new(method) else { return 0.0 };
    let sig = c"()F";
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallFloatMethod) else {
            return 0.0;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return 0.0;
        }
        let v = call(env, act, mid);
        if clear_exc(env) { 0.0 } else { v }
    })
    .unwrap_or(0.0)
}

fn call_string(method: &str) -> Option<String> {
    let Ok(m) = CString::new(method) else { return None };
    let sig = c"()Ljava/lang/String;";
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallObjectMethod) else {
            return None;
        };
        let mid = get_mid(env, cls, m.as_ptr(), sig.as_ptr());
        if mid.is_null() || clear_exc(env) {
            return None;
        }
        let obj = call(env, act, mid);
        if clear_exc(env) {
            return None;
        }
        take_jstring(env, obj as jstring)
    })
    .flatten()
}

/// Called from `RustudioActivity` via JNI whenever safe cutouts or IME height change.
pub fn on_window_metrics(l: f32, t: f32, r: f32, b: f32, ime_h: f32) {
    SAFE_INSETS_DP_BITS[0].store(l.max(0.0).to_bits(), Ordering::Relaxed);
    SAFE_INSETS_DP_BITS[1].store(t.max(0.0).to_bits(), Ordering::Relaxed);
    SAFE_INSETS_DP_BITS[2].store(r.max(0.0).to_bits(), Ordering::Relaxed);
    SAFE_INSETS_DP_BITS[3].store(b.max(0.0).to_bits(), Ordering::Relaxed);
    IME_HEIGHT_DP_BITS.store(ime_h.max(0.0).to_bits(), Ordering::Relaxed);
}

/// Called from `RustudioActivity` via JNI when the OS soft keyboard closes externally.
pub fn on_input_blurred() {
    INPUT_BLURRED.store(true, Ordering::Release);
}

/// Called from `RustudioActivity` via JNI when an IME event is enqueued.
pub fn on_ime_events_dirty() {
    HAS_IME_EVENTS.store(true, Ordering::Release);
}

/// Called from `RustudioActivity` via JNI when an incoming `ACTION_VIEW` file arrives.
pub fn on_pending_open_dirty() {
    HAS_PENDING_OPEN.store(true, Ordering::Release);
}

/// Called from `RustudioActivity` via JNI when hardware keyboard state changes.
pub fn on_hardware_keyboard_changed(active: bool) {
    HAS_HARDWARE_KEYBOARD.store(active, Ordering::Relaxed);
    HARDWARE_KEYBOARD_CHECKED.store(true, Ordering::Release);
}

/// Called from `RustudioActivity` via JNI when primary clipboard availability
/// changes (from `OnPrimaryClipChangedListener`, `onWindowFocusChanged(true)`,
/// or `clipboardSet`). Avoids blocking `android_main` or triggering Android 12+
/// clipboard-read toast notifications just to check whether Paste is enabled.
pub fn on_has_clipboard_text(has_text: bool) {
    HAS_CLIPBOARD_TEXT.store(has_text, Ordering::Relaxed);
}

/// Non-blocking cached check for whether the Android system clipboard currently
/// advertises text content.
pub fn has_clipboard_text() -> bool {
    HAS_CLIPBOARD_TEXT.load(Ordering::Relaxed)
}

/// Pulls safe insets and IME height from Java once (called on init/resume).
pub fn refresh_window_metrics() {
    let insets = poll_safe_insets_dp_jni();
    let ime_h = call_float("getImeHeightDp").max(0.0);
    on_window_metrics(insets[0], insets[1], insets[2], insets[3], ime_h);
    let hw_kb = call_bool("hasHardwareKeyboard");
    on_hardware_keyboard_changed(hw_kb);
}

fn poll_safe_insets_dp_jni() -> [f32; 4] {
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call), Some(get_len), Some(get_region)) = (
            (**env).GetMethodID,
            (**env).CallObjectMethod,
            (**env).GetArrayLength,
            (**env).GetFloatArrayRegion,
        ) else {
            return [0.0; 4];
        };
        let mid = get_mid(env, cls, c"getSafeInsetsDp".as_ptr(), c"()[F".as_ptr());
        if mid.is_null() || clear_exc(env) {
            return [0.0; 4];
        }
        let arr = call(env, act, mid) as jfloatArray;
        if arr.is_null() || clear_exc(env) {
            return [0.0; 4];
        }
        let mut out = [0.0f32; 4];
        if get_len(env, arr) >= 4 {
            get_region(env, arr, 0, 4, out.as_mut_ptr());
            clear_exc(env);
        }
        delete_local_ref(env, arr);
        out.map(|v| v.max(0.0))
    })
    .unwrap_or([0.0; 4])
}

pub fn safe_insets_dp() -> [f32; 4] {
    [
        f32::from_bits(SAFE_INSETS_DP_BITS[0].load(Ordering::Relaxed)),
        f32::from_bits(SAFE_INSETS_DP_BITS[1].load(Ordering::Relaxed)),
        f32::from_bits(SAFE_INSETS_DP_BITS[2].load(Ordering::Relaxed)),
        f32::from_bits(SAFE_INSETS_DP_BITS[3].load(Ordering::Relaxed)),
    ]
}

pub fn ime_height_dp() -> f32 {
    f32::from_bits(IME_HEIGHT_DP_BITS.load(Ordering::Relaxed))
}

pub fn take_input_blurred() -> bool {
    INPUT_BLURRED.swap(false, Ordering::AcqRel)
}

pub fn show_keyboard() {
    INPUT_BLURRED.store(false, Ordering::Release);
    call_void("showKeyboard");
}

pub fn hide_keyboard() {
    INPUT_BLURRED.store(false, Ordering::Release);
    call_void("hideKeyboard");
}

pub fn reset_ime_composition() {
    call_void("resetImeComposition");
}

/// Engages or releases Android API 26+ hardware pointer capture on `RustudioActivity`.
pub fn set_pointer_capture(capture: bool) {
    let _ = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallVoidMethod) else {
            return;
        };
        let mid = get_mid(env, cls, c"setPointerCapture".as_ptr(), c"(Z)V".as_ptr());
        if mid.is_null() || clear_exc(env) {
            return;
        }
        call(env, act, mid, jni_sys::jint::from(capture));
        clear_exc(env);
    });
}

/// Drains queued IME events from `RustudioActivity`'s `ImeBridgeView`.
/// Zero-JNI fast path when no IME events were enqueued since the last frame.
pub fn take_ime_events() -> Vec<String> {
    if !HAS_IME_EVENTS.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    let Some(raw) = call_string("takeImeEvents") else {
        return Vec::new();
    };
    raw.split('\u{001E}')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn set_orientation(mode: u8) {
    call_void_int("setOrientationMode", mode as i32);
}

pub fn haptic(kind: u8) {
    call_void_int("performHaptic", kind as i32);
}

pub fn clipboard_set(text: &str) {
    HAS_CLIPBOARD_TEXT.store(!text.is_empty(), Ordering::Relaxed);
    call_void_str("clipboardSet", text);
}

pub fn clipboard_get() -> Option<String> {
    let out = call_string("clipboardGet");
    HAS_CLIPBOARD_TEXT.store(out.is_some(), Ordering::Relaxed);
    out
}

pub fn share_text(title: &str, text: &str) -> bool {
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallBooleanMethod) else {
            return false;
        };
        let mid = get_mid(
            env,
            cls,
            c"shareText".as_ptr(),
            c"(Ljava/lang/String;Ljava/lang/String;)Z".as_ptr(),
        );
        if mid.is_null() || clear_exc(env) {
            return false;
        }
        let jt = new_jstring(env, title);
        let jb = new_jstring(env, text);
        let v = if !jt.is_null() && !jb.is_null() {
            let r = call(env, act, mid, jt, jb);
            !clear_exc(env) && r != 0
        } else {
            false
        };
        delete_local_ref(env, jt);
        delete_local_ref(env, jb);
        v
    })
    .unwrap_or(false)
}

pub fn open_url(url: &str) {
    call_void_str("openUrl", url);
}

pub fn low_memory() -> bool {
    if LOW_MEMORY.load(Ordering::Relaxed) {
        return true;
    }
    // Avoid issuing a synchronous ActivityManager.getMemoryInfo() Binder IPC
    // on every frame (24-60x/s in Play mode); poll JNI at most every 2s.
    static LAST_CHECK: std::sync::Mutex<Option<(crate::time::Instant, bool)>> =
        std::sync::Mutex::new(None);
    if let Ok(mut guard) = LAST_CHECK.lock() {
        if let Some((at, cached)) = *guard {
            if at.elapsed() < std::time::Duration::from_secs(2) {
                return cached;
            }
        }
        let val = call_bool("isLowMemory");
        *guard = Some((crate::time::Instant::now(), val));
        return val;
    }
    call_bool("isLowMemory")
}

pub fn memory_stats_mb() -> Option<(u64, u64)> {
    let used = crate::platform::resident_bytes()? / (1024 * 1024);
    let avail_mb = call_int("getAvailableMemoryMb").max(0) as u64;
    Some((used, avail_mb))
}

pub fn take_pending_open_url() -> Option<PathBuf> {
    if !HAS_PENDING_OPEN.swap(false, Ordering::AcqRel) {
        return None;
    }
    call_string("takePendingOpenPath").map(PathBuf::from)
}

pub fn file_dialog(mode: u8, title: &str, default_name: &str, extensions_csv: &str) -> Vec<PathBuf> {
    let raw = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallObjectMethod) else {
            return None;
        };
        let mid = get_mid(
            env,
            cls,
            c"runFileDialog".as_ptr(),
            c"(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;".as_ptr(),
        );
        if mid.is_null() || clear_exc(env) {
            return None;
        }
        let jt = new_jstring(env, title);
        let jn = new_jstring(env, default_name);
        let je = new_jstring(env, extensions_csv);
        let out = if !jt.is_null() && !jn.is_null() && !je.is_null() {
            let obj = call(env, act, mid, mode as jint, jt, jn, je);
            if clear_exc(env) {
                None
            } else {
                take_jstring(env, obj as jstring)
            }
        } else {
            None
        };
        delete_local_ref(env, jt);
        delete_local_ref(env, jn);
        delete_local_ref(env, je);
        out
    })
    .flatten();

    raw.map(|s| {
        s.lines()
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect()
    })
    .unwrap_or_default()
}

pub fn alert(title: &str, body: &str) {
    let _ = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallVoidMethod) else {
            return;
        };
        let mid = get_mid(
            env,
            cls,
            c"showAlert".as_ptr(),
            c"(Ljava/lang/String;Ljava/lang/String;)V".as_ptr(),
        );
        if mid.is_null() || clear_exc(env) {
            return;
        }
        let jt = new_jstring(env, title);
        let jb = new_jstring(env, body);
        if !jt.is_null() && !jb.is_null() {
            call(env, act, mid, jt, jb);
            clear_exc(env);
        }
        delete_local_ref(env, jt);
        delete_local_ref(env, jb);
    });
}

/// Returns `true` when launched via Firebase Test Lab's
/// `com.google.intent.action.TEST_LOOP` intent.
pub fn is_test_loop() -> bool {
    call_bool("isTestLoop")
}

/// Returns the device's smallest screen width in density-independent pixels
/// (`Configuration.smallestScreenWidthDp`), cached after the Android runtime is
/// initialized so per-frame UI checks stay lock- and JNI-free.
pub fn smallest_screen_width_dp() -> f32 {
    let bits = SMALLEST_WIDTH_DP_BITS.load(Ordering::Relaxed);
    if bits != 0 {
        return f32::from_bits(bits);
    }
    if RUNTIME.read().ok().is_none_or(|g| g.is_none()) {
        return 0.0;
    }
    let dp = call_float("getSmallestScreenWidthDp").max(0.0);
    if dp > 0.0 {
        SMALLEST_WIDTH_DP_BITS.store(dp.to_bits(), Ordering::Relaxed);
    }
    dp
}

/// Returns `true` when running inside ChromeOS's Android container (ARC / ARCVM).
pub fn is_chromeos() -> bool {
    call_bool("isChromeOs")
}

/// Returns `true` when an attached physical QWERTY keyboard is currently active.
pub fn has_hardware_keyboard() -> bool {
    if HARDWARE_KEYBOARD_CHECKED.load(Ordering::Acquire) {
        return HAS_HARDWARE_KEYBOARD.load(Ordering::Relaxed);
    }
    let active = call_bool("hasHardwareKeyboard");
    on_hardware_keyboard_changed(active);
    active
}

/// Returns the `scenario` extra for a Firebase Test Lab Game Loop launch (default 1).
pub fn test_loop_scenario() -> i32 {
    call_int("getTestLoopScenario")
}

/// Finishes the Android activity cleanly (used when a Test Loop finishes).
pub fn finish_activity() {
    call_void("finishCleanly");
}

/// Returns the user-accessible external logs directory
/// (`Android/data/io.github.rippelz.rustudio/files/Logs`).
pub fn logs_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| call_string("getExternalLogsDir").map(PathBuf::from))
        .clone()
}

/// Returns a sanitized short device model tag (e.g. `SM_S918B`, `Pixel_8`).
pub fn device_model_tag() -> String {
    call_string("getDeviceModelTag").unwrap_or_else(|| "android".to_string())
}

/// Returns detailed device hardware/OS/display/RAM metadata.
pub fn device_info() -> String {
    call_string("getDeviceInfo").unwrap_or_default()
}

/// Returns the installed Android `versionCode` from `PackageManager`.
pub fn app_version_code() -> u64 {
    with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallLongMethod) else {
            return 0u64;
        };
        let mid = get_mid(env, cls, c"getAppVersionCode".as_ptr(), c"()J".as_ptr());
        if mid.is_null() || clear_exc(env) {
            return 0u64;
        }
        let v = call(env, act, mid);
        if clear_exc(env) || v < 0 { 0 } else { v as u64 }
    })
    .unwrap_or(0)
}

/// Returns the device's primary ABI (e.g. `"arm64-v8a"` or `"x86_64"`).
pub fn primary_abi() -> String {
    call_string("getPrimaryAbi").unwrap_or_else(|| "arm64-v8a".to_string())
}

/// Returns `true` if the user has enabled "Install unknown apps" for Rustudio.
pub fn can_install_packages() -> bool {
    call_bool("canInstallPackages")
}

/// Streams a verified APK file into Android's `PackageInstaller` so the OS
/// prompts the user to update Rustudio in place.
///
/// Returns `Err("PERMISSION_REQUIRED")` after opening Android's
/// "Install unknown apps" settings screen when permission is not yet granted.
pub fn install_apk(apk_path: &std::path::Path) -> Result<(), String> {
    let Some(path_str) = apk_path.to_str() else {
        return Err("invalid APK path".into());
    };
    let res = with_activity(|env, act, cls| unsafe {
        let (Some(get_mid), Some(call)) = ((**env).GetMethodID, (**env).CallObjectMethod) else {
            return None;
        };
        let mid = get_mid(
            env,
            cls,
            c"installApk".as_ptr(),
            c"(Ljava/lang/String;)Ljava/lang/String;".as_ptr(),
        );
        if mid.is_null() || clear_exc(env) {
            return None;
        }
        let jp = new_jstring(env, path_str);
        let out = if !jp.is_null() {
            let obj = call(env, act, mid, jp);
            if clear_exc(env) {
                None
            } else {
                take_jstring(env, obj as jstring)
            }
        } else {
            None
        };
        delete_local_ref(env, jp);
        out
    })
    .flatten();

    match res.as_deref() {
        Some("OK") => Ok(()),
        Some("PERMISSION_REQUIRED") => Err("PERMISSION_REQUIRED".into()),
        Some(s) if s.starts_with("ERR:") => Err(s[4..].to_string()),
        Some(other) => Err(other.to_string()),
        None => Err("Android installer bridge unavailable".into()),
    }
}
