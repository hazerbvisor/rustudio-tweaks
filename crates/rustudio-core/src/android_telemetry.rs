//! Automatic early-release diagnostic & performance telemetry for mobile
//! (Android and iOS).
//!
//! Streams scrubbed device specs, GPU/renderer capabilities, 10-second
//! frame-timing / hitch / memory heartbeats, warnings/errors, and previous
//! crash reports to `https://web.rustudio.org/__debug_log` (or
//! `RUSTUDIO_DEBUG_REPORT_URL`) on a single non-blocking background thread.
//!
//! Enabled by default on Android and iOS early releases; can be disabled via
//! `RUSTUDIO_NO_AUTO_TELEMETRY=1` or the setting `android_auto_telemetry=false`.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::log as core_log;

const DEFAULT_URL: &str = "https://web.rustudio.org/__debug_log";
const BATCH_MAX_BYTES: usize = 52 * 1024;
const BATCH_MAX_LINES: usize = 160;
const QUEUE_MAX_LINES: usize = 800;
const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
const FLUSH_THRESHOLD: usize = 32;
const PERF_WINDOW_INTERVAL: Duration = Duration::from_secs(10);

struct QueueState {
    lines: VecDeque<String>,
    flush_requested: bool,
}

struct Telemetry {
    sid: String,
    url: String,
    queue: Mutex<QueueState>,
    wake: Condvar,
}

static STATE: OnceLock<Telemetry> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);

struct PerfWindow {
    started: Instant,
    frame_ms: Vec<f32>,
    cpu_ms: Vec<f32>,
    hitch_33: u32,
    hitch_100: u32,
}

impl PerfWindow {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            frame_ms: Vec::with_capacity(720),
            cpu_ms: Vec::with_capacity(720),
            hitch_33: 0,
            hitch_100: 0,
        }
    }
}

static PERF: OnceLock<Mutex<PerfWindow>> = OnceLock::new();

fn resolve_url() -> String {
    std::env::var("RUSTUDIO_DEBUG_REPORT_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_string())
}

pub fn enabled() -> bool {
    if std::env::var_os("RUSTUDIO_NO_AUTO_TELEMETRY").is_some() {
        return false;
    }
    ENABLED.load(Ordering::Relaxed) && crate::rustudio_settings::android_auto_telemetry()
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    crate::rustudio_settings::set_bool("android_auto_telemetry", on);
    crate::rustudio_settings::flush();
}

pub fn session_id() -> &'static str {
    #[cfg(target_os = "ios")]
    const FALLBACK: &str = "ios-init";
    #[cfg(not(target_os = "ios"))]
    const FALLBACK: &str = "and-init";
    STATE.get().map(|s| s.sid.as_str()).unwrap_or(FALLBACK)
}

#[cfg(target_os = "ios")]
fn ios_uname() -> (String, String, String) {
    // SAFETY: `libc::uname` writes NUL-terminated C strings into a zeroed `utsname`.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return (String::new(), String::new(), String::new());
    }
    let to_str = |buf: &[libc::c_char]| -> String {
        unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    (to_str(&u.machine), to_str(&u.sysname), to_str(&u.release))
}

#[cfg(target_os = "ios")]
fn platform_device_model_tag() -> String {
    ios_uname().0.replace(',', "_")
}

#[cfg(target_os = "android")]
fn platform_device_model_tag() -> String {
    crate::android_ffi::device_model_tag()
}

#[cfg(target_os = "ios")]
fn platform_device_info() -> String {
    let (machine, sysname, release) = ios_uname();
    let (used_mb, avail_mb) = crate::ios_ffi::memory_stats_mb();
    let ram_mb = crate::platform::ios_total_ram_bytes().map_or(0, |b| b >> 20);
    format!(
        "machine={machine} sys={sysname} rel={release} ram={ram_mb}MiB footprint={used_mb}MiB avail={avail_mb}MiB"
    )
}

#[cfg(target_os = "android")]
fn platform_device_info() -> String {
    crate::android_ffi::device_info()
}

/// Initializes the mobile auto-telemetry background sender and emits boot,
/// hardware, and any previous unseen crash reports.
pub fn init(version: &str, git_sha: Option<&str>) {
    if STATE.get().is_some() {
        return;
    }
    #[cfg(target_os = "ios")]
    const PREFIX: &str = "ios";
    #[cfg(not(target_os = "ios"))]
    const PREFIX: &str = "and";

    let model = platform_device_model_tag();
    let short_model: String = model
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(12)
        .collect();
    let tag = if short_model.is_empty() {
        PREFIX.to_string()
    } else {
        format!("{PREFIX}-{short_model}")
    };
    let sid = core_log::generate_report_id(&tag);
    let url = resolve_url();

    let telemetry = Telemetry {
        sid: sid.clone(),
        url,
        queue: Mutex::new(QueueState {
            lines: VecDeque::with_capacity(128),
            flush_requested: false,
        }),
        wake: Condvar::new(),
    };
    if STATE.set(telemetry).is_err() {
        return;
    }
    let _ = PERF.set(Mutex::new(PerfWindow::new()));

    let _ = std::thread::Builder::new()
        .name("mobile-telemetry".into())
        .spawn(worker_loop);

    let ver = match git_sha.filter(|s| !s.trim().is_empty()) {
        Some(sha) => format!("{version} ({sha})"),
        None => version.to_string(),
    };
    #[cfg(target_os = "android")]
    let boot_line = format!(
        "platform={}/{} version={ver} sid={sid} test_loop={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::android_ffi::is_test_loop()
    );
    #[cfg(target_os = "ios")]
    let boot_line = format!(
        "platform={}/{} version={ver} sid={sid}",
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    push("boot", &boot_line);
    let dev = platform_device_info();
    if !dev.is_empty() {
        push("device", &dev);
    }
    upload_previous_crashes();
    flush_now();
}

/// Enqueues a single scrubbed line tagged with the Android session ID.
pub fn push(tag: &str, msg: &str) {
    if !enabled() {
        return;
    }
    let Some(t) = STATE.get() else {
        return;
    };
    let clean = core_log::scrub_secrets(msg)
        .replace('\r', " ")
        .replace('\n', " | ");
    let bounded = if clean.len() > 1400 {
        let end = clean.floor_char_boundary(1400);
        format!("{}…", &clean[..end])
    } else {
        clean
    };
    let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let line = format!("[{}] [{tag}] {ts} {bounded}", t.sid);

    if let Ok(mut q) = t.queue.lock() {
        while q.lines.len() >= QUEUE_MAX_LINES {
            q.lines.pop_front();
        }
        q.lines.push_back(line);
        if q.lines.len() >= FLUSH_THRESHOLD {
            q.flush_requested = true;
            t.wake.notify_one();
        }
    }
}

/// Called from `DiagnosticLogger` on Android for log records worth streaming.
pub fn record_log(level: ::log::Level, target: &str, text: &str) {
    if !enabled() || STATE.get().is_none() {
        return;
    }
    let keep = level <= ::log::Level::Warn
        || matches!(
            target,
            "rustudio::mem"
                | "rustudio::perf"
                | "rustudio::gpu"
                | "rustudio::load"
                | "rustudio::crash"
                | "rustudio::android"
                | "rustudio::ios"
                | "rustudio::mcp"
                | "rustudio::assistant"
                | "rustudio::play"
                | "rustudio::ime"
                | "rustudio::input"
                | "rustudio_core::load_trace"
        )
        || target.starts_with("rustudio_render")
        || target.starts_with("rustudio_android")
        || target.starts_with("rustudio_ios");
    if !keep {
        return;
    }
    let tag = match level {
        ::log::Level::Error => "error",
        ::log::Level::Warn => "warn",
        _ => "info",
    };
    push(tag, &format!("{target}: {text}"));
    if level == ::log::Level::Error {
        flush_now();
    }
}

/// Resets the current performance window (e.g. on Android `resumed`) so
/// backgrounded wall time never skews the next heartbeat's FPS calculation.
pub fn reset_perf_window() {
    let Some(cell) = PERF.get() else {
        return;
    };
    if let Ok(mut w) = cell.lock() {
        w.started = Instant::now();
        w.frame_ms.clear();
        w.cpu_ms.clear();
        w.hitch_33 = 0;
        w.hitch_100 = 0;
    }
}

/// Records a single frame's wall delta and CPU/UI work time in milliseconds.
pub fn record_frame(dt_ms: f32, cpu_ms: f32) {
    if !enabled() {
        return;
    }
    let Some(cell) = PERF.get() else {
        return;
    };
    if let Ok(mut w) = cell.try_lock() {
        let dt = dt_ms.clamp(0.0, 10_000.0);
        let cpu = cpu_ms.clamp(0.0, 10_000.0);
        if w.frame_ms.len() < 4096 {
            w.frame_ms.push(dt);
            w.cpu_ms.push(cpu);
        }
        if dt > 33.4 {
            w.hitch_33 = w.hitch_33.saturating_add(1);
        }
        if dt > 100.0 {
            w.hitch_100 = w.hitch_100.saturating_add(1);
        }
    }
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f32 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Emits a detailed 10-second performance + memory heartbeat if the window elapsed.
pub fn maybe_emit_perf_heartbeat(
    mode: &str,
    viewport_w: u32,
    viewport_h: u32,
    dpr: f32,
    memory_detail: impl FnOnce() -> String,
) {
    if !enabled() {
        return;
    }
    let Some(cell) = PERF.get() else {
        return;
    };
    let snapshot = {
        let Ok(mut w) = cell.try_lock() else {
            return;
        };
        if w.started.elapsed() < PERF_WINDOW_INTERVAL || w.frame_ms.is_empty() {
            return;
        }
        let elapsed_s = w.started.elapsed().as_secs_f32().max(0.001);
        w.started = Instant::now();
        let frames = std::mem::take(&mut w.frame_ms);
        let cpus = std::mem::take(&mut w.cpu_ms);
        let h33 = w.hitch_33;
        let h100 = w.hitch_100;
        w.hitch_33 = 0;
        w.hitch_100 = 0;
        w.frame_ms.reserve(720);
        w.cpu_ms.reserve(720);
        (elapsed_s, frames, cpus, h33, h100)
    };

    let (elapsed_s, mut frames, mut cpus, h33, h100) = snapshot;
    let n = frames.len();
    let sum_dt: f32 = frames.iter().sum();
    let avg_dt = sum_dt / n as f32;
    let avg_fps = (n as f32 / elapsed_s).min(999.9);
    let avg_cpu: f32 = cpus.iter().sum::<f32>() / n as f32;
    frames.sort_by(|a, b| a.total_cmp(b));
    cpus.sort_by(|a, b| a.total_cmp(b));

    let p50_dt = percentile(&frames, 0.50);
    let p95_dt = percentile(&frames, 0.95);
    let p99_dt = percentile(&frames, 0.99);
    let max_dt = *frames.last().unwrap_or(&0.0);
    let p95_cpu = percentile(&cpus, 0.95);
    let max_cpu = *cpus.last().unwrap_or(&0.0);

    let (rss_mb, avail_mb) = crate::platform::memory_stats_mb().unwrap_or((0, 0));
    let low_mem = avail_mb > 0 && avail_mb < 384;
    let gpu = core_log::boot_meta().gpu;
    let detail = memory_detail();

    let line = format!(
        "mode={mode} vp={viewport_w}x{viewport_h}@{dpr:.2} fps={avg_fps:.1} n={n} dt_ms=({avg_dt:.1}/p50={p50_dt:.1}/p95={p95_dt:.1}/p99={p99_dt:.1}/max={max_dt:.1}) cpu_ms=({avg_cpu:.1}/p95={p95_cpu:.1}/max={max_cpu:.1}) hitch=(>33ms:{h33},>100ms:{h100}) rss={rss_mb}MiB avail={avail_mb}MiB low_mem={low_mem} gpu={gpu} | {detail}"
    );
    log::info!(target: "rustudio::perf", "{line}");
}

/// Wakes the background thread to POST queued lines immediately.
pub fn flush_now() {
    let Some(t) = STATE.get() else {
        return;
    };
    if let Ok(mut q) = t.queue.lock() {
        if !q.lines.is_empty() {
            q.flush_requested = true;
            t.wake.notify_one();
        }
    }
}

fn upload_previous_crashes() {
    let dir = crate::crash::dir();
    let marker = dir.join(".uploaded");
    let uploaded: HashSet<String> = std::fs::read_to_string(&marker)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();

    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            n.len() > 16
                && n.ends_with(".txt")
                && n.as_bytes()[..8].iter().all(u8::is_ascii_digit)
                && n.as_bytes()[8] == b'-'
                && !uploaded.contains(n)
        })
        .collect();
    files.sort();
    // Upload at most the 2 newest un-uploaded crashes to keep startup payload tight.
    let start = files.len().saturating_sub(2);
    let mut newly_marked = Vec::new();
    for path in &files[start..] {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Ok(raw) = std::fs::read_to_string(path) {
            push("prev_crash", &format!("file={name}"));
            for line in raw.lines().take(120) {
                if !line.trim().is_empty() {
                    push("prev_crash", line);
                }
            }
            newly_marked.push(name.to_string());
        }
    }
    if !newly_marked.is_empty() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&marker) {
            for name in newly_marked {
                let _ = writeln!(f, "{name}");
            }
        }
    }
}

fn worker_loop() {
    let Some(t) = STATE.get() else {
        return;
    };
    #[cfg(target_os = "ios")]
    const USER_AGENT: &str = concat!("rustudio-ios/", env!("CARGO_PKG_VERSION"));
    #[cfg(not(target_os = "ios"))]
    const USER_AGENT: &str = concat!("rustudio-android/", env!("CARGO_PKG_VERSION"));

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .user_agent(USER_AGENT)
        .http_status_as_error(false)
        .build()
        .into();

    let mut backoff = Duration::from_secs(0);

    loop {
        let wait = if backoff.is_zero() {
            FLUSH_INTERVAL
        } else {
            backoff
        };
        let batch = {
            let Ok(mut q) = t.queue.lock() else {
                return;
            };
            if q.lines.is_empty() || !backoff.is_zero() {
                q = match t.wake.wait_timeout(q, wait) {
                    Ok((g, _)) => g,
                    Err(e) => e.into_inner().0,
                };
            }
            q.flush_requested = false;
            if q.lines.is_empty() {
                backoff = Duration::from_secs(0);
                continue;
            }
            let mut out = Vec::new();
            let mut bytes = 0usize;
            while let Some(front) = q.lines.front() {
                let add = front.len() + 1;
                if !out.is_empty() && (out.len() >= BATCH_MAX_LINES || bytes + add > BATCH_MAX_BYTES) {
                    break;
                }
                if let Some(line) = q.lines.pop_front() {
                    bytes += add;
                    out.push(line);
                }
            }
            out
        };

        if batch.is_empty() {
            continue;
        }
        let body = batch.join("\n");
        let ok = match agent
            .post(&t.url)
            .header("Content-Type", "text/plain; charset=utf-8")
            .send(body.as_bytes())
        {
            Ok(resp) => (200..300).contains(&resp.status().as_u16()),
            Err(_) => false,
        };

        if ok {
            backoff = Duration::from_secs(0);
        } else {
            // Re-queue failed batch at front (best effort within queue cap) and back off.
            if let Ok(mut q) = t.queue.lock() {
                for line in batch.into_iter().rev() {
                    if q.lines.len() < QUEUE_MAX_LINES {
                        q.lines.push_front(line);
                    }
                }
            }
            backoff = if backoff.is_zero() {
                Duration::from_secs(15)
            } else {
                (backoff * 2).min(Duration::from_secs(60))
            };
        }
    }
}
