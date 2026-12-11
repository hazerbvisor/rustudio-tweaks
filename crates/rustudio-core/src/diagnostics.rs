//! Per-process diagnostic logs for desktop support.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const RETENTION: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const LOG_QUEUE_CAP: usize = 1024;

static SESSION: OnceLock<Session> = OnceLock::new();

enum LogCmd {
    Record {
        level: ::log::Level,
        target: String,
        text: String,
        flush: bool,
    },
    Flush,
}

struct Session {
    path: PathBuf,
    writer: Arc<Mutex<BufWriter<File>>>,
    tx: Option<SyncSender<LogCmd>>,
}

fn dir() -> PathBuf {
    #[cfg(target_os = "android")]
    if let Some(ext) = crate::android_ffi::logs_dir() {
        return ext;
    }
    crate::paths::cache().join("rustudio").join("logs")
}

pub fn path() -> Option<&'static Path> {
    SESSION.get().map(|session| session.path.as_path())
}

pub fn open_folder() -> io::Result<()> {
    let dir = dir();
    fs::create_dir_all(&dir)?;
    if std::env::var_os("RUSTUDIO_NO_OPEN").is_none() {
        crate::platform::open_path(&dir)?;
    }
    Ok(())
}

fn create_session() -> io::Result<Session> {
    let dir = dir();
    fs::create_dir_all(&dir)?;
    for entry in fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s.starts_with("rustudio-") && s.ends_with(".log"))
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > RETENTION)
        {
            let _ = fs::remove_file(entry.path());
        }
    }

    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f");
    let path = dir.join(format!("rustudio-{stamp}-{}.log", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path)?;
    let writer = Arc::new(Mutex::new(BufWriter::with_capacity(16 * 1024, file)));
    let (tx, rx) = mpsc::sync_channel::<LogCmd>(LOG_QUEUE_CAP);
    let bg_writer = Arc::clone(&writer);
    let spawned = std::thread::Builder::new()
        .name("rustudio-log".into())
        .spawn(move || {
            let mut dirty = false;
            loop {
                let msg = if dirty {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(m) => Some(m),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Ok(mut w) = bg_writer.lock() {
                                let _ = w.flush();
                            }
                            dirty = false;
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(m) => Some(m),
                        Err(_) => break,
                    }
                };
                if let Some(cmd) = msg {
                    match cmd {
                        LogCmd::Record { level, target, text, flush } => {
                            if let Ok(mut w) = bg_writer.lock() {
                                write_record(&mut w, level, &target, &text);
                                if flush {
                                    let _ = w.flush();
                                    dirty = false;
                                } else {
                                    dirty = true;
                                }
                            }
                        }
                        LogCmd::Flush => {
                            if let Ok(mut w) = bg_writer.lock() {
                                let _ = w.flush();
                            }
                            dirty = false;
                        }
                    }
                }
            }
            if let Ok(mut w) = bg_writer.lock() {
                let _ = w.flush();
            }
        })
        .is_ok();
    Ok(Session {
        path,
        writer,
        tx: spawned.then_some(tx),
    })
}

pub fn init() {
    if SESSION.get().is_some() {
        return;
    }
    match create_session() {
        Ok(session) => {
            if SESSION.set(session).is_ok() {
                if ::log::set_logger(&DiagnosticLogger).is_ok() {
                    ::log::set_max_level(::log::LevelFilter::Info);
                }
            }
        }
        Err(error) => eprintln!("Could not create a diagnostic log: {error}"),
    }
}

struct DiagnosticLogger;

impl ::log::Log for DiagnosticLogger {
    fn enabled(&self, metadata: &::log::Metadata<'_>) -> bool {
        let target = metadata.target();
        metadata.level() <= ::log::Level::Info && target.starts_with("rustudio")
            // The graphics stack's warnings and errors: a lost device or a
            // refused allocation is otherwise only a panic with no cause.
            || metadata.level() <= ::log::Level::Warn
                && ["wgpu", "naga", "egui_wgpu", "eframe"].iter().any(|t| target.starts_with(t))
    }

    fn log(&self, record: &::log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let text = record.args().to_string();
        #[cfg(target_os = "android")]
        write_android_logcat(record.level(), record.target(), &text);
        #[cfg(any(target_os = "android", target_os = "ios"))]
        crate::android_telemetry::record_log(record.level(), record.target(), &text);
        if let Some(session) = SESSION.get() {
            let urgent = record.level() <= ::log::Level::Warn;
            if let Some(tx) = session.tx.as_ref() {
                let _ = tx.try_send(LogCmd::Record {
                    level: record.level(),
                    target: record.target().to_owned(),
                    text,
                    flush: urgent,
                });
            } else if let Ok(mut writer) = session.writer.lock() {
                write_record(&mut writer, record.level(), record.target(), &text);
                if urgent {
                    let _ = writer.flush();
                }
            }
        }
    }

    fn flush(&self) {
        if let Some(session) = SESSION.get() {
            if let Some(tx) = session.tx.as_ref() {
                let _ = tx.try_send(LogCmd::Flush);
            } else if let Ok(mut writer) = session.writer.lock() {
                let _ = writer.flush();
            }
        }
    }
}

#[cfg(target_os = "android")]
fn write_android_logcat(level: ::log::Level, target: &str, text: &str) {
    use android_log_sys::{__android_log_write, LogPriority};
    let prio = match level {
        ::log::Level::Error => LogPriority::ERROR,
        ::log::Level::Warn => LogPriority::WARN,
        ::log::Level::Info => LogPriority::INFO,
        ::log::Level::Debug => LogPriority::DEBUG,
        ::log::Level::Trace => LogPriority::VERBOSE,
    } as std::os::raw::c_int;
    let sanitized = sanitize_log_text(text);
    let msg = format!("{target}: {sanitized}");
    if let Ok(c_msg) = std::ffi::CString::new(msg.replace('\0', " ")) {
        // SAFETY: both pointers are valid NUL-terminated C strings.
        unsafe {
            __android_log_write(prio, c"Rustudio".as_ptr(), c_msg.as_ptr());
        }
    }
}

fn sanitize_log_text(text: &str) -> std::borrow::Cow<'_, str> {
    // Omit messages that look like they carry raw session cookies or auth headers.
    let lower = text.to_ascii_lowercase();
    if [
        "roblosecurity",
        "warning:-do-not-share",
        "authorization:",
        "cookie:",
        "x-csrf-token:",
        "bearer ",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return std::borrow::Cow::Borrowed("[message omitted because it may contain credentials]");
    }
    let bounded = text.get(..text.floor_char_boundary(8192)).unwrap_or(text);
    if !bounded.contains("://") {
        return std::borrow::Cow::Borrowed(bounded);
    }
    // Keep URLs readable for diagnostics (e.g. rbxassetid://, https://host/path)
    // while stripping any embedded userinfo (user:pass@) and signed query/fragment.
    let mut out = String::with_capacity(bounded.len());
    let mut rest = bounded;
    while let Some(scheme_sep) = rest.find("://") {
        let after_sep = scheme_sep + 3;
        let url_end = rest[after_sep..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}'))
            .map(|i| after_sep + i)
            .unwrap_or(rest.len());
        out.push_str(&rest[..after_sep]);
        let body = &rest[after_sep..url_end];
        let (path_part, has_query) = match body.find(['?', '#']) {
            Some(q) => (&body[..q], body.as_bytes()[q] == b'?'),
            None => (body, false),
        };
        let authority_end = path_part.find('/').unwrap_or(path_part.len());
        let authority = &path_part[..authority_end];
        let clean_body = match authority.rfind('@') {
            Some(at) => {
                out.push_str("[redacted]@");
                &path_part[at + 1..]
            }
            None => path_part,
        };
        out.push_str(clean_body);
        if has_query {
            out.push_str("?[redacted]");
        }
        rest = &rest[url_end..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn write_record(writer: &mut BufWriter<File>, level: ::log::Level, target: &str, text: &str) {
    let text = sanitize_log_text(text);

    if writer
        .stream_position()
        .is_ok_and(|position| position >= MAX_BYTES)
    {
        let _ = writer.flush();
        if writer.get_mut().set_len(0).and_then(|()| writer.rewind()).is_err() {
            return;
        }
        let _ = writeln!(writer, "Diagnostic log restarted after reaching 4 MiB");
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let _ = writeln!(writer, "{now} {level:5} {target} {:?}", text.as_ref());
}

/// The panic hook can run while the logging lock is already held.
pub(crate) fn panic_at(location: &str) {
    if let Some(session) = SESSION.get() {
        if let Ok(mut writer) = session.writer.try_lock() {
            write_record(
                &mut writer,
                ::log::Level::Error,
                "rustudio::crash",
                &format!("Panic at {location}; see crash report"),
            );
            let _ = writer.flush();
        }
    }
}

/// Best-effort diagnostic line for a native crash (e.g. Windows SEH).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn fatal_note(note: &str) {
    if let Some(session) = SESSION.get() {
        if let Ok(mut writer) = session.writer.try_lock() {
            write_record(&mut writer, ::log::Level::Error, "rustudio::crash", note);
            let _ = writer.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_log_text;

    #[test]
    fn redacts_secrets_but_keeps_sanitized_urls() {
        assert_eq!(
            sanitize_log_text("Cookie: .ROBLOSECURITY=secret"),
            "[message omitted because it may contain credentials]"
        );
        assert_eq!(
            sanitize_log_text("Authorization: Bearer abc123"),
            "[message omitted because it may contain credentials]"
        );
        assert_eq!(
            sanitize_log_text("failed to load rbxassetid://12345"),
            "failed to load rbxassetid://12345"
        );
        assert_eq!(
            sanitize_log_text("GET https://user:pw@cdn.example.com/asset/1?sig=secret&exp=9 failed"),
            "GET https://[redacted]@cdn.example.com/asset/1?[redacted] failed"
        );
    }
}
