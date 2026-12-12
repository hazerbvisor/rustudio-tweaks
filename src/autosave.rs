//! Local Auto-Recovery (autosave) for unsaved places and models.
//!
//! Periodically snapshots dirty documents into a dedicated AutoSaves folder
//! (`$XDG_STATE_HOME/rustudio/AutoSaves` on Linux, `Application Support/rustudio/AutoSaves`
//! on macOS, `%LOCALAPPDATA%\rustudio\AutoSaves` on Windows, or `RUSTUDIO_AUTOSAVE_DIR`)
//! without ever silently overwriting the user's working `.rbxl` / `.rbxlx` file.
//!
//! Design properties:
//! - **Non-blocking:** snapshots the DOM (`Document::save_snapshot`) while restoring
//!   any active Animation Editor pose and syncing the editor camera, then encodes
//!   binary `.rbxl` / `.rbxm` and writes to disk on a background thread.
//! - **Crash-safe:** writes to a private (`0o600` on Unix) temp file in the same
//!   directory, `sync_data`s it, and atomically renames it into place. Data file is
//!   always committed before its JSON sidecar in `.meta/<id>.json`.
//! - **Multi-instance safe:** each open session owns a unique per-process entry ID
//!   and only reuses its own recovery file. On startup, entries owned by dead PIDs
//!   (and not dismissed) are surfaced in the Auto-Recovery prompt; live sibling
//!   windows are never disturbed.
//! - **Clean lifecycle:** manual save, clean document switch/close, or clean app
//!   exit removes the session's active recovery file (and cancels/cleans up any
//!   in-flight background write for that document). Recovering a file restores its
//!   original path/cloud metadata, marks it dirty, and adopts the recovery file
//!   until the user saves or cleanly closes it.
//! - **Studio Settings parity:** wired to `Studio["Auto-Recovery Enabled"]`
//!   (default `true`) and `Studio["Auto-Recovery Interval (Minutes)"]` (default `5`),
//!   plus `File > Open Auto Saves`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use egui::RichText;
use rustudio_account::CloudOrigin;
use rustudio_core::doc::{DocKind, Document};
use rustudio_core::time::{Duration, Instant};
use rustudio_engine::theme;
use serde::{Deserialize, Serialize};

use crate::app::{Editor, Harness, PendingAction};

const META_VERSION: u32 = 1;
const META_DIR_NAME: &str = ".meta";
const DISMISSED_RETENTION_SECS: u64 = 14 * 24 * 60 * 60;
const MAX_DISMISSED_ENTRIES: usize = 20;
const STALE_TMP_SECS: u64 = 60 * 60;
const SAVED_BADGE_SECS: u64 = 4;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Metadata stored alongside each recovery file in `<AutoSaves>/.meta/<id>.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecoveryMeta {
    pub version: u32,
    pub id: String,
    pub pid: u32,
    pub file_name: String,
    pub title: String,
    pub kind: String,
    #[serde(default)]
    pub original_path: Option<PathBuf>,
    #[serde(default)]
    pub cloud: Option<CloudOrigin>,
    #[serde(default)]
    pub project_file: Option<PathBuf>,
    pub saved_at_unix: u64,
    pub revision: u64,
    #[serde(default)]
    pub instance_count: usize,
    #[serde(default)]
    pub byte_size: u64,
    #[serde(default)]
    pub dismissed: bool,
}

/// A recovery entry discovered in the AutoSaves folder.
#[derive(Clone, Debug)]
pub struct RecoveryEntry {
    pub data_path: PathBuf,
    pub meta_path: Option<PathBuf>,
    pub meta: Option<RecoveryMeta>,
    pub title: String,
    pub kind: DocKind,
    pub saved_at_unix: u64,
    pub byte_size: u64,
    pub instance_count: Option<usize>,
    pub owner_alive: bool,
    pub is_current_session: bool,
    pub dismissed: bool,
}

impl RecoveryEntry {
    pub fn id(&self) -> Option<&str> {
        self.meta.as_ref().map(|m| m.id.as_str())
    }

    pub fn original_path(&self) -> Option<&Path> {
        self.meta.as_ref().and_then(|m| m.original_path.as_deref())
    }

    pub fn cloud(&self) -> Option<&CloudOrigin> {
        self.meta.as_ref().and_then(|m| m.cloud.as_ref())
    }

    pub fn source_summary(&self) -> String {
        if let Some(p) = self.original_path() {
            return p.display().to_string();
        }
        if let Some(c) = self.cloud() {
            if !c.experience.is_empty() && c.experience != c.name {
                return format!("Roblox: {} / {} (v{})", c.experience, c.name, c.version);
            }
            return format!("Roblox place {} (v{})", c.place_id, c.version);
        }
        if let Some(proj) = self.meta.as_ref().and_then(|m| m.project_file.as_deref()) {
            return format!("Project: {}", proj.display());
        }
        if self.meta.is_none() {
            return self.data_path.display().to_string();
        }
        match self.kind {
            DocKind::Place => "Unsaved local place".to_string(),
            DocKind::Model => "Unsaved local model".to_string(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct InFlightJob {
    entry_id: String,
    data_path: PathBuf,
    meta_path: PathBuf,
    rx: std::sync::mpsc::Receiver<JobOutcome>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
struct JobOutcome {
    doc_id: u64,
    revision: u64,
    meta: RecoveryMeta,
    data_path: PathBuf,
    meta_path: PathBuf,
    result: Result<(), String>,
}

/// Runtime state of the local Auto-Recovery subsystem.
pub struct AutoSaveState {
    pub enabled: bool,
    pub root: PathBuf,
    tracked_doc_id: Option<u64>,
    dirty_since: Option<Instant>,
    last_autosaved_rev: Option<u64>,
    last_autosave_at: Option<Instant>,
    last_autosave_unix: Option<u64>,
    last_error: Option<String>,
    active_entry: Option<RecoveryMeta>,
    #[cfg(not(target_arch = "wasm32"))]
    in_flight: Option<InFlightJob>,
    cancelled_entries: HashSet<String>,
    pub pending_recoveries: Vec<RecoveryEntry>,
    pub recovery_prompt_open: bool,
    pub browser_open: bool,
    browser_entries: Vec<RecoveryEntry>,
}

impl Default for AutoSaveState {
    fn default() -> Self {
        Self::disabled()
    }
}

impl AutoSaveState {
    /// Disabled state (used for headless/test/web runs).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            root: autosave_dir(),
            tracked_doc_id: None,
            dirty_since: None,
            last_autosaved_rev: None,
            last_autosave_at: None,
            last_autosave_unix: None,
            last_error: None,
            active_entry: None,
            #[cfg(not(target_arch = "wasm32"))]
            in_flight: None,
            cancelled_entries: HashSet::new(),
            pending_recoveries: Vec::new(),
            recovery_prompt_open: false,
            browser_open: false,
            browser_entries: Vec::new(),
        }
    }

    /// Initializes local Auto-Recovery for an interactive run, scanning for
    /// crash-recovery files left behind by dead sessions.
    pub fn new(harness: &Harness) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = harness;
            return Self::disabled();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let enabled = is_enabled_for_run(harness);
            let root = autosave_dir();
            Self::with_dir(root, enabled)
        }
    }

    /// Initializes with an explicit directory (also used by unit tests).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn with_dir(root: PathBuf, enabled: bool) -> Self {
        let mut st = Self {
            enabled,
            root,
            tracked_doc_id: None,
            dirty_since: None,
            last_autosaved_rev: None,
            last_autosave_at: None,
            last_autosave_unix: None,
            last_error: None,
            active_entry: None,
            in_flight: None,
            cancelled_entries: HashSet::new(),
            pending_recoveries: Vec::new(),
            recovery_prompt_open: false,
            browser_open: false,
            browser_entries: Vec::new(),
        };
        if enabled {
            let all = scan_and_clean_dir(&st.root, None);
            let recoverable: Vec<RecoveryEntry> = all
                .into_iter()
                .filter(|e| e.meta.is_some() && !e.owner_alive && !e.dismissed)
                .collect();
            if !recoverable.is_empty() {
                st.pending_recoveries = recoverable;
                st.recovery_prompt_open = true;
            }
        }
        st
    }

    /// Whether a background autosave write is currently running.
    pub fn is_saving(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.in_flight.is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    /// Short, unobtrusive status text for the status bar, if any.
    pub fn status_badge(&self) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if self.is_saving() {
            return Some("Auto-saving…");
        }
        if let Some(at) = self.last_autosave_at {
            if at.elapsed() <= Duration::from_secs(SAVED_BADGE_SECS) {
                return Some("Auto-saved");
            }
        }
        None
    }

    /// Refreshes the in-app Auto Saves browser list from disk.
    pub fn refresh_browser(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let active_id = self.active_entry.as_ref().map(|m| m.id.as_str());
            self.browser_entries = scan_and_clean_dir(&self.root, active_id);
        }
    }

    /// Opens the in-app Auto Saves browser window and refreshes its entries.
    pub fn open_browser(&mut self) {
        self.refresh_browser();
        self.browser_open = true;
    }

    /// Called when the current document is manually saved (`Ctrl+S` / `Save As` / cloud save).
    /// Removes the now-stale auto-recovery snapshot so a later crash without
    /// new edits will not offer an older copy.
    pub fn on_manual_save(&mut self, doc_id: u64) {
        if self.tracked_doc_id == Some(doc_id) || self.active_entry.is_some() {
            self.clear_active_files();
        }
        self.dirty_since = None;
        self.last_autosaved_rev = None;
        self.last_error = None;
    }

    /// Called when the current document is cleanly replaced or closed
    /// (after saving or explicit user confirmation to discard).
    pub fn on_document_closed(&mut self) {
        self.clear_active_files();
        self.tracked_doc_id = None;
        self.dirty_since = None;
        self.last_autosaved_rev = None;
        self.last_autosave_at = None;
        self.last_autosave_unix = None;
        self.last_error = None;
    }

    /// Called on clean application exit (`File > Exit`, window close after
    /// confirm, or `File > Restart`). Waits briefly for any in-flight write
    /// and removes the active session's recovery files.
    pub fn on_clean_exit(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(mut job) = self.in_flight.take() {
            self.cancelled_entries.insert(job.entry_id.clone());
            // Wait for the background writer so we can remove its output cleanly.
            if let Some(handle) = job.handle.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&job.data_path);
            let _ = std::fs::remove_file(&job.meta_path);
        }
        self.clear_active_files();
    }

    /// Adopts a recovered entry as the active session's recovery file so it
    /// remains protected if the app crashes again before the user saves, and
    /// is automatically cleaned up once saved or cleanly closed.
    pub fn adopt_recovered(&mut self, doc_id: u64, doc_rev: u64, entry: &RecoveryEntry) {
        self.tracked_doc_id = Some(doc_id);
        self.dirty_since = None;
        self.last_autosaved_rev = Some(doc_rev);
        self.last_autosave_unix = Some(entry.saved_at_unix);
        self.last_error = None;

        #[cfg(not(target_arch = "wasm32"))]
        if let Some(mut meta) = entry.meta.clone() {
            meta.pid = std::process::id();
            meta.revision = doc_rev;
            meta.dismissed = false;
            let mp = meta_path(&self.root, &meta.id);
            if let Ok(json) = serde_json::to_vec_pretty(&meta) {
                let _ = atomic_write_file(&mp, &json);
            }
            self.active_entry = Some(meta);
        }

        self.pending_recoveries.retain(|e| e.data_path != entry.data_path);
        if self.pending_recoveries.is_empty() {
            self.recovery_prompt_open = false;
        }
        if self.browser_open {
            self.refresh_browser();
        }
    }

    fn clear_active_files(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(job) = &self.in_flight {
                self.cancelled_entries.insert(job.entry_id.clone());
            }
            if let Some(meta) = self.active_entry.take() {
                remove_entry_files(&self.root, &meta);
            }
            if self.browser_open {
                self.refresh_browser();
            }
        }
    }
}

/// Whether local autosave is active for this run (plain interactive runs,
/// or explicitly opted in with `RUSTUDIO_AUTOSAVE_DIR`; disabled by
/// `RUSTUDIO_NO_AUTOSAVE=1`).
pub fn is_enabled_for_run(harness: &Harness) -> bool {
    if cfg!(target_arch = "wasm32") {
        return false;
    }
    if std::env::var_os("RUSTUDIO_NO_AUTOSAVE").is_some() {
        return false;
    }
    if std::env::var_os("RUSTUDIO_AUTOSAVE_DIR").is_some_and(|v| !v.is_empty()) {
        return true;
    }
    harness.plain() && std::env::var_os("RUSTUDIO_NO_LAYOUT").is_none()
}

/// Directory holding local Auto-Recovery `.rbxl` / `.rbxm` files.
pub fn autosave_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTUDIO_AUTOSAVE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    rustudio_core::paths::state().join("rustudio").join("AutoSaves")
}

/// Effective autosave interval from Studio Settings (or `RUSTUDIO_AUTOSAVE_INTERVAL_SECS` override).
pub fn autosave_interval() -> Duration {
    if let Ok(raw) = std::env::var("RUSTUDIO_AUTOSAVE_INTERVAL_SECS") {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            if secs > 0 {
                return Duration::from_secs(secs);
            }
        }
    }
    let mins = crate::studio_settings::auto_recovery_interval_minutes().max(1);
    Duration::from_secs(u64::from(mins) * 60)
}

/// Opens the AutoSaves folder in the system file manager.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    if std::env::var_os("RUSTUDIO_NO_OPEN").is_none() {
        rustudio_core::platform::open_path(dir)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- Editor hooks

impl Editor {
    /// Per-frame local Auto-Recovery tick: polls background completions,
    /// cleans up when a document becomes clean, and schedules periodic
    /// background snapshots while editing.
    pub fn autosave_tick(&mut self, ctx: &egui::Context) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = ctx;
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let edit_doc_id = self
                .game
                .play_saved_doc()
                .map(|d| d.id)
                .unwrap_or(self.game.doc.id);
            let edit_doc_dirty = self
                .game
                .play_saved_doc()
                .map(|d| d.dirty())
                .unwrap_or(self.game.doc.dirty());

            // 1. Poll any in-flight background write first (even on Start Page or Play).
            let mut finished: Option<JobOutcome> = None;
            let mut disconnected = false;
            if let Some(job) = self.autosave.in_flight.as_ref() {
                match job.rx.try_recv() {
                    Ok(outcome) => finished = Some(outcome),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(Duration::from_millis(250));
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                    }
                }
            }
            if disconnected {
                self.autosave.in_flight = None;
                self.autosave.dirty_since = Some(Instant::now());
            }
            if let Some(outcome) = finished {
                if let Some(mut job) = self.autosave.in_flight.take() {
                    if let Some(handle) = job.handle.take() {
                        let _ = handle.join();
                    }
                }
                let cancelled = self.autosave.cancelled_entries.remove(&outcome.meta.id);
                let still_relevant = !cancelled
                    && !self.start.visible
                    && outcome.doc_id == edit_doc_id
                    && edit_doc_dirty;
                match outcome.result {
                    Ok(()) if still_relevant => {
                        self.autosave.tracked_doc_id = Some(outcome.doc_id);
                        self.autosave.last_autosaved_rev = Some(outcome.revision);
                        self.autosave.last_autosave_at = Some(Instant::now());
                        self.autosave.last_autosave_unix = Some(outcome.meta.saved_at_unix);
                        self.autosave.last_error = None;
                        self.autosave.dirty_since = None;
                        self.autosave.active_entry = Some(outcome.meta.clone());
                        log::info!(
                            target: "rustudio::autosave",
                            "Auto-saved '{}' ({} bytes, {} instances) to {}",
                            outcome.meta.title,
                            outcome.meta.byte_size,
                            outcome.meta.instance_count,
                            outcome.data_path.display()
                        );
                        if self.autosave.browser_open {
                            self.autosave.refresh_browser();
                        }
                    }
                    Ok(()) => {
                        // Document was saved, closed, or switched while the worker
                        // was serializing: immediately remove the stale output.
                        let _ = std::fs::remove_file(&outcome.data_path);
                        let _ = std::fs::remove_file(&outcome.meta_path);
                    }
                    Err(err) => {
                        let _ = std::fs::remove_file(&outcome.data_path);
                        let _ = std::fs::remove_file(&outcome.meta_path);
                        if still_relevant {
                            log::warn!(target: "rustudio::autosave", "Auto-save failed: {err}");
                            self.warn(format!("Auto-Recovery save failed: {err}"));
                            self.autosave.last_error = Some(err);
                            self.autosave.dirty_since = Some(Instant::now());
                        }
                    }
                }
            }

            if !self.autosave.enabled {
                return;
            }

            // Never clobber or snapshot while in Play mode; the edit doc is parked
            // in `play_saved_doc()`.
            if self.game.play.is_some() || self.start.visible || self.place_loading() {
                return;
            }

            let doc_id = self.game.doc.id;
            let doc_rev = self.game.doc.revision;
            let doc_dirty = self.game.doc.dirty();

            // Clean up if document became clean (e.g. saved to Roblox or file).
            if !doc_dirty {
                if self.autosave.active_entry.is_some()
                    || self.autosave.dirty_since.is_some()
                    || self.autosave.last_autosaved_rev.is_some()
                {
                    self.autosave.on_manual_save(doc_id);
                }
                return;
            }

            // Live Team Create is autosaved by the server and script drafts are
            // persisted by DraftStore. Disconnected Team Create or local copies
            // still get local auto-recovery.
            if self.live_team_create_ids().is_some() {
                self.autosave.dirty_since = None;
                return;
            }

            // Folder projects sync mapped files immediately; only autosave if the
            // place itself has unsaved changes outside mapped files.
            if self.project.as_ref().is_some_and(|st| !st.place_dirty) {
                self.autosave.dirty_since = None;
                return;
            }

            if !crate::studio_settings::auto_recovery_enabled() {
                self.autosave.dirty_since = None;
                return;
            }

            // Already autosaved this exact revision.
            if self.autosave.tracked_doc_id == Some(doc_id)
                && self.autosave.last_autosaved_rev == Some(doc_rev)
            {
                self.autosave.dirty_since = None;
                return;
            }

            if self.autosave.in_flight.is_some() {
                return;
            }

            let now = Instant::now();
            let since = *self.autosave.dirty_since.get_or_insert(now);
            let interval = autosave_interval();
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= interval {
                // Defer slightly until an active viewport drag finishes so we
                // don't clone a half-dragged state or hitch mouse motion.
                if self.drag.is_none() && self.pinch_scale.is_none() {
                    self.start_autosave_job();
                } else {
                    ctx.request_repaint_after(Duration::from_millis(100));
                }
            } else {
                // Ensure an idle window still wakes up to write its autosave.
                let rem = interval.saturating_sub(elapsed);
                ctx.request_repaint_after(rem);
            }
        }
    }

    /// Triggers an immediate background Auto-Recovery snapshot of the open
    /// document (used both by the periodic timer and the "Auto-Save Now" button).
    pub fn trigger_autosave_now(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.start.visible || self.game.play.is_some() || self.place_loading() {
                return;
            }
            if self.autosave.in_flight.is_some() {
                return;
            }
            self.start_autosave_job();
        }
    }

    /// Synchronous flush for mobile OS suspend (`suspended()` on Android/iOS),
    /// where the OS may terminate the process in the background without calling `on_exit`.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn autosave_on_suspend(&mut self) {
        if !self.autosave.enabled
            || !crate::studio_settings::auto_recovery_enabled()
            || self.start.visible
            || self.game.play.is_some()
            || self.place_loading()
            || self.live_team_create_ids().is_some()
        {
            return;
        }
        if !self.game.doc.dirty() {
            return;
        }
        let doc_id = self.game.doc.id;
        let doc_rev = self.game.doc.revision;
        if self.autosave.tracked_doc_id == Some(doc_id)
            && self.autosave.last_autosaved_rev == Some(doc_rev)
        {
            return;
        }
        if let Some(mut job) = self.autosave.in_flight.take() {
            if let Some(handle) = job.handle.take() {
                let _ = handle.join();
            }
        }
        let Some((snapshot, meta, data_path, m_path)) = self.prepare_autosave_snapshot() else {
            return;
        };
        if let Ok(updated_meta) = write_autosave_save_snapshot(snapshot, meta, &data_path, &m_path) {
            self.autosave.tracked_doc_id = Some(doc_id);
            self.autosave.last_autosaved_rev = Some(doc_rev);
            self.autosave.last_autosave_at = Some(Instant::now());
            self.autosave.last_autosave_unix = Some(updated_meta.saved_at_unix);
            self.autosave.dirty_since = None;
            self.autosave.active_entry = Some(updated_meta);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn prepare_autosave_snapshot(
        &mut self,
    ) -> Option<(rustudio_core::doc::SaveSnapshot, RecoveryMeta, PathBuf, PathBuf)> {
        self.game.sync_camera_to_doc();
        let snapshot = self.with_restored_anim_pose(|ed| ed.game.doc.save_snapshot_async());
        let doc = &self.game.doc;
        let now_unix = now_unix_secs();
        let pid = std::process::id();
        let ext = match doc.kind {
            DocKind::Place => "rbxl",
            DocKind::Model => "rbxm",
        };

        // Reuse the active recovery file for this editing session when possible
        // so disk usage stays bounded to one file per active session.
        let (id, file_name) = match &self.autosave.active_entry {
            Some(prev)
                if self.autosave.tracked_doc_id == Some(doc.id)
                    && prev.kind == kind_str(doc.kind)
                    && is_safe_file_name(&prev.file_name) =>
            {
                (prev.id.clone(), prev.file_name.clone())
            }
            _ => {
                let id = format!("p{pid}-d{}-t{now_unix}", doc.id);
                let stem = sanitize_title_stem(&doc.title);
                let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
                let file_name = format!("{stem}_AutoRecovery_{stamp}_d{}.{ext}", doc.id);
                (id, file_name)
            }
        };

        // `instance_count` is computed on the autosave worker from `snapshot`
        // so the UI thread never walks the DOM.
        let meta = RecoveryMeta {
            version: META_VERSION,
            id: id.clone(),
            pid,
            file_name: file_name.clone(),
            title: doc.title.clone(),
            kind: kind_str(doc.kind).to_string(),
            original_path: doc.path.clone(),
            cloud: doc.cloud.clone(),
            project_file: self.project.as_ref().map(|p| p.file.clone()),
            saved_at_unix: now_unix,
            revision: doc.revision,
            instance_count: 0,
            byte_size: 0,
            dismissed: false,
        };
        let data_path = self.autosave.root.join(&file_name);
        let m_path = meta_path(&self.autosave.root, &id);
        Some((snapshot, meta, data_path, m_path))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn start_autosave_job(&mut self) {
        let doc_id = self.game.doc.id;
        let revision = self.game.doc.revision;
        let Some((snapshot, meta, data_path, m_path)) = self.prepare_autosave_snapshot() else {
            return;
        };
        let entry_id = meta.id.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let dp_clone = data_path.clone();
        let mp_clone = m_path.clone();
        let spawned = std::thread::Builder::new()
            .name("rustudio-autosave".into())
            .spawn(move || {
                let res = write_autosave_save_snapshot(snapshot, meta.clone(), &dp_clone, &mp_clone);
                let outcome = match res {
                    Ok(updated_meta) => JobOutcome {
                        doc_id,
                        revision,
                        meta: updated_meta,
                        data_path: dp_clone,
                        meta_path: mp_clone,
                        result: Ok(()),
                    },
                    Err(e) => JobOutcome {
                        doc_id,
                        revision,
                        meta,
                        data_path: dp_clone,
                        meta_path: mp_clone,
                        result: Err(e),
                    },
                };
                let _ = tx.send(outcome);
            });
        match spawned {
            Ok(handle) => {
                self.autosave.in_flight = Some(InFlightJob {
                    entry_id,
                    data_path,
                    meta_path: m_path,
                    rx,
                    handle: Some(handle),
                });
            }
            Err(err) => {
                self.autosave.last_error = Some(format!("Could not start auto-save worker: {err}"));
                self.autosave.dirty_since = Some(Instant::now());
            }
        }
    }

    /// Loads a recovery entry into the editor, restoring its original path /
    /// cloud identity and marking it dirty so `Ctrl+S` saves back cleanly.
    pub fn recover_autosave(&mut self, entry: RecoveryEntry) {
        match Document::open(&entry.data_path) {
            Ok(mut doc) => {
                let n = doc.dom.descendants().count();
                if let Some(meta) = &entry.meta {
                    doc.path = meta.original_path.clone();
                    doc.title = meta.title.clone();
                    doc.cloud = meta.cloud.clone();
                } else {
                    // Opening a raw file from AutoSaves without metadata:
                    // clear path so Ctrl+S prompts for Save As instead of
                    // saving inside the AutoSaves folder.
                    doc.path = None;
                }
                doc.mark_dirty();
                let title = doc.title.clone();
                self.set_document(doc);
                self.start.visible = false;
                let doc_id = self.game.doc.id;
                let doc_rev = self.game.doc.revision;
                self.autosave.adopt_recovered(doc_id, doc_rev, &entry);
                self.info(format!(
                    "Recovered '{title}' from Auto-Recovery ({n} instances) — press Ctrl+S to save"
                ));
            }
            Err(err) => {
                self.error(format!(
                    "Could not recover '{}': {err}",
                    entry.data_path.display()
                ));
            }
        }
    }

    /// Renders the startup Auto-Recovery modal and the `File > Open Auto Saves` window.
    pub fn autosave_windows(&mut self, ctx: &egui::Context) {
        self.recovery_prompt_ui(ctx);
        self.autosave_browser_ui(ctx);
    }

    fn recovery_prompt_ui(&mut self, ctx: &egui::Context) {
        if !self.autosave.recovery_prompt_open || self.autosave.pending_recoveries.is_empty() {
            self.autosave.recovery_prompt_open = false;
            return;
        }
        let mut recover_entry: Option<RecoveryEntry> = None;
        let mut discard_idx: Option<usize> = None;
        let mut discard_all = false;
        let mut keep_for_later = false;
        let mut open_dir_clicked = false;
        let now_unix = now_unix_secs();
        let count = self.autosave.pending_recoveries.len();

        let screen = ctx.content_rect();
        let modal_w = (screen.width() - 48.0).clamp(320.0, 580.0);

        let modal_frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::panel())
            .stroke(egui::Stroke::new(1.0, theme::divider()))
            .inner_margin(egui::Margin::ZERO);

        egui::Modal::new(egui::Id::new("autosave_recovery_prompt"))
            .frame(modal_frame)
            .backdrop_color(egui::Color32::from_black_alpha(120))
            .show(ctx, |ui| {
                ui.set_width(modal_w);
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);

                // Content header & list
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: 22,
                        right: 22,
                        top: 18,
                        bottom: 16,
                    })
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Recover Unsaved Work")
                                .size(18.0)
                                .strong()
                                .color(theme::text()),
                        );
                        ui.add_space(4.0);
                        let sub = if count == 1 {
                            "1 unsaved file was preserved from a session that did not close cleanly."
                                .to_string()
                        } else {
                            format!(
                                "{count} unsaved files were preserved from sessions that did not close cleanly."
                            )
                        };
                        ui.label(RichText::new(sub).size(12.0).color(theme::text_dim()));
                        ui.add_space(10.0);
                        let sep = ui.allocate_space(egui::vec2(ui.available_width(), 1.0)).1;
                        ui.painter().rect_filled(sep, 0.0, theme::divider());
                        ui.add_space(12.0);

                        egui::ScrollArea::vertical()
                            .id_salt("autosave_recovery_list")
                            .max_height(310.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                for (idx, entry) in
                                    self.autosave.pending_recoveries.iter().enumerate()
                                {
                                    let (badge_text, badge_col) = if entry.cloud().is_some() {
                                        ("Roblox", theme::accent())
                                    } else if entry.original_path().is_some() {
                                        ("Local", theme::accent())
                                    } else {
                                        ("Unsaved", theme::warn())
                                    };
                                    let act = paint_recovery_card(
                                        ui,
                                        entry,
                                        now_unix,
                                        badge_text,
                                        badge_col,
                                        CardStyle {
                                            can_recover: true,
                                            can_delete: true,
                                            recover_disabled_tip: "",
                                            delete_label: "Discard",
                                            delete_tip: "Discard recovery file permanently",
                                        },
                                    );
                                    if act.recover {
                                        recover_entry = Some(entry.clone());
                                    }
                                    if act.delete {
                                        discard_idx = Some(idx);
                                    }
                                }
                            });
                    });

                // Sticky footer matching Experience Settings
                let sep = ui.allocate_space(egui::vec2(ui.available_width(), 1.0)).1;
                ui.painter().rect_filled(sep, 0.0, theme::divider());

                egui::Frame::NONE
                    .fill(theme::panel_dark())
                    .inner_margin(egui::Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(ui.available_width(), 30.0),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                let keep_btn = egui::Button::new(
                                    RichText::new("Keep for Later")
                                        .size(12.5)
                                        .color(theme::text()),
                                )
                                .fill(theme::panel_alt())
                                .stroke(egui::Stroke::new(1.0, theme::divider()))
                                .corner_radius(egui::CornerRadius::same(4))
                                .min_size(egui::vec2(108.0, 30.0));
                                if ui
                                    .add(keep_btn)
                                    .on_hover_text(
                                        "Dismiss this prompt and keep files in File > Open Auto Saves",
                                    )
                                    .clicked()
                                {
                                    keep_for_later = true;
                                }

                                if count > 1 {
                                    ui.add_space(6.0);
                                    let disc_btn = egui::Button::new(
                                        RichText::new("Discard All")
                                            .size(12.5)
                                            .color(theme::error()),
                                    )
                                    .fill(theme::panel_alt())
                                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                                    .corner_radius(egui::CornerRadius::same(4))
                                    .min_size(egui::vec2(92.0, 30.0));
                                    if ui.add(disc_btn).clicked() {
                                        discard_all = true;
                                    }
                                }

                                ui.with_layout(
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        #[cfg(not(any(
                                            target_arch = "wasm32",
                                            target_os = "android"
                                        )))]
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Open Auto Saves Folder ↗")
                                                        .size(12.0)
                                                        .color(theme::accent()),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            open_dir_clicked = true;
                                        }
                                    },
                                );
                            },
                        );
                    });
            });

        if open_dir_clicked {
            if let Err(err) = open_folder(&self.autosave.root) {
                self.error(format!("Could not open Auto Saves folder: {err}"));
            }
        }
        if let Some(entry) = recover_entry {
            self.request(PendingAction::RecoverAutoSave(Box::new(entry)));
        } else if let Some(idx) = discard_idx {
            if idx < self.autosave.pending_recoveries.len() {
                let removed = self.autosave.pending_recoveries.remove(idx);
                delete_recovery_entry(&removed);
                if self.autosave.pending_recoveries.is_empty() {
                    self.autosave.recovery_prompt_open = false;
                }
                if self.autosave.browser_open {
                    self.autosave.refresh_browser();
                }
            }
        } else if discard_all {
            let items = std::mem::take(&mut self.autosave.pending_recoveries);
            for item in items {
                delete_recovery_entry(&item);
            }
            self.autosave.recovery_prompt_open = false;
            if self.autosave.browser_open {
                self.autosave.refresh_browser();
            }
        } else if keep_for_later {
            let items = std::mem::take(&mut self.autosave.pending_recoveries);
            for item in &items {
                mark_entry_dismissed(&self.autosave.root, item);
            }
            self.autosave.recovery_prompt_open = false;
            if self.autosave.browser_open {
                self.autosave.refresh_browser();
            }
        }
    }

    fn autosave_browser_ui(&mut self, ctx: &egui::Context) {
        if !self.autosave.browser_open {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.autosave.browser_open = false;
            return;
        }

        let mut open = true;
        let mut close_clicked = false;
        let mut open_entry: Option<RecoveryEntry> = None;
        let mut delete_idx: Option<usize> = None;
        let mut open_dir_clicked = false;
        let mut refresh_clicked = false;
        let mut save_now_clicked = false;
        let mut open_settings_clicked = false;
        let now_unix = now_unix_secs();

        let enabled_setting = crate::studio_settings::auto_recovery_enabled();
        let interval_mins = crate::studio_settings::auto_recovery_interval_minutes();
        let is_saving = self.autosave.is_saving();
        let can_save_now = !self.start.visible
            && self.game.play.is_none()
            && !self.place_loading()
            && self.game.doc.dirty()
            && !is_saving
            && self.live_team_create_ids().is_none();

        let screen = ctx.content_rect();
        let win_size = egui::vec2(640.0, 440.0).min(screen.size() - egui::Vec2::splat(40.0));
        let win_frame = egui::Frame::window(&ctx.global_style())
            .fill(theme::panel())
            .inner_margin(egui::Margin::ZERO)
            .stroke(egui::Stroke::new(1.0, theme::divider()));

        const FOOTER_H: f32 = 50.0;

        egui::Window::new("Auto Saves")
            .id(egui::Id::new("autosave_browser_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .frame(win_frame)
            .min_size(egui::vec2(480.0, 320.0))
            .default_size(win_size)
            .default_pos(screen.center() - win_size * 0.5)
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let full = egui::Rect::from_min_size(
                    avail.min,
                    egui::vec2(avail.width().max(320.0), avail.height().max(240.0)),
                );
                ui.allocate_rect(full, egui::Sense::hover());

                let body_h = (full.height() - FOOTER_H - 1.0).max(140.0);
                let hsep_rect = egui::Rect::from_min_size(
                    egui::pos2(full.min.x, full.min.y + body_h),
                    egui::vec2(full.width(), 1.0),
                );
                let footer_rect = egui::Rect::from_min_max(
                    egui::pos2(full.min.x, hsep_rect.max.y),
                    full.max,
                );
                let content_outer = egui::Rect::from_min_size(
                    full.min,
                    egui::vec2(full.width(), body_h),
                );

                {
                    let p = ui.painter();
                    p.rect_filled(content_outer, 0.0, theme::panel());
                    p.rect_filled(footer_rect, 0.0, theme::panel_dark());
                    p.rect_filled(hsep_rect, 0.0, theme::divider());
                }

                // ---- Content Area (matching Experience Settings layout) ----
                let content_inner = egui::Rect::from_min_max(
                    egui::pos2(content_outer.min.x + 22.0, content_outer.min.y + 16.0),
                    egui::pos2(
                        (content_outer.max.x - 22.0).max(content_outer.min.x + 180.0),
                        (content_outer.max.y - 12.0).max(content_outer.min.y + 80.0),
                    ),
                );
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(content_inner)
                        .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    |ui| {
                        ui.set_clip_rect(content_outer);

                        // Page header row (matches Basic Info + Refresh in Experience Settings)
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Auto Saves")
                                    .size(19.0)
                                    .strong()
                                    .color(theme::text()),
                            );
                            ui.add_space(4.0);
                            if status_tag_btn(ui, enabled_setting, interval_mins).clicked() {
                                open_settings_clicked = true;
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Settings…")
                                                    .size(11.5)
                                                    .color(theme::text()),
                                            )
                                            .fill(theme::panel_alt())
                                            .corner_radius(egui::CornerRadius::same(3)),
                                        )
                                        .on_hover_text("Open Auto-Recovery in Studio Settings")
                                        .clicked()
                                    {
                                        open_settings_clicked = true;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Refresh")
                                                    .size(11.5)
                                                    .color(theme::text()),
                                            )
                                            .fill(theme::panel_alt())
                                            .corner_radius(egui::CornerRadius::same(3)),
                                        )
                                        .on_hover_text("Rescan Auto Saves folder")
                                        .clicked()
                                    {
                                        refresh_clicked = true;
                                    }
                                },
                            );
                        });
                        ui.add_space(8.0);
                        let sep = ui.allocate_space(egui::vec2(ui.available_width(), 1.0)).1;
                        ui.painter().rect_filled(sep, 0.0, theme::divider());
                        ui.add_space(10.0);

                        if let Some(err) = &self.autosave.last_error {
                            egui::Frame::NONE
                                .fill(theme::error().gamma_multiply(0.14))
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    theme::error().gamma_multiply(0.55),
                                ))
                                .corner_radius(egui::CornerRadius::same(4))
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("Last error: {err}"))
                                            .size(12.0)
                                            .color(theme::error()),
                                    );
                                });
                            ui.add_space(10.0);
                        }

                        if self.autosave.browser_entries.is_empty() {
                            // Truly centered inside the remaining content rect
                            let rem = ui.available_rect_before_wrap();
                            let block_h = 84.0_f32;
                            let top_y = (rem.center().y - block_h * 0.5).max(rem.min.y + 8.0);
                            let centered_rect = egui::Rect::from_min_max(
                                egui::pos2(rem.min.x, top_y),
                                rem.max,
                            );
                            ui.scope_builder(
                                egui::UiBuilder::new()
                                    .max_rect(centered_rect)
                                    .layout(egui::Layout::top_down(egui::Align::Center)),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 6.0;
                                    let (ic, col) = if enabled_setting {
                                        ("shield-check", theme::success())
                                    } else {
                                        ("clock-off", theme::warn())
                                    };
                                    let (ir, _) = ui.allocate_exact_size(
                                        egui::vec2(26.0, 26.0),
                                        egui::Sense::hover(),
                                    );
                                    rustudio_engine::ti::paint(ui.painter(), ir, ic, col);
                                    ui.label(
                                        RichText::new("No Auto-Recovery files right now")
                                            .size(13.5)
                                            .strong()
                                            .color(theme::text()),
                                    );
                                    ui.label(
                                        RichText::new(
                                            "Recovery snapshots are saved automatically while you edit and removed once you save or close cleanly.",
                                        )
                                        .size(12.0)
                                        .color(theme::text_dim()),
                                    );
                                },
                            );
                        } else {
                            let total_bytes: u64 = self
                                .autosave
                                .browser_entries
                                .iter()
                                .map(|e| e.byte_size)
                                .sum();
                            let n = self.autosave.browser_entries.len();
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(if n == 1 {
                                        "1 snapshot".to_string()
                                    } else {
                                        format!("{n} snapshots")
                                    })
                                    .size(11.5)
                                    .color(theme::text_dim()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{} total",
                                                format_bytes(total_bytes)
                                            ))
                                            .size(11.5)
                                            .color(theme::text_dim()),
                                        );
                                    },
                                );
                            });
                            ui.add_space(8.0);

                            egui::ScrollArea::vertical()
                                .id_salt("autosave_browser_list")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 8.0;
                                    for (idx, entry) in
                                        self.autosave.browser_entries.iter().enumerate()
                                    {
                                        let (tag, tag_col) = if entry.is_current_session {
                                            ("Current Session", theme::success())
                                        } else if entry.owner_alive {
                                            ("Another Window", theme::warn())
                                        } else if entry.meta.is_some() {
                                            ("Recoverable", theme::accent())
                                        } else {
                                            ("File", theme::text_dim())
                                        };
                                        let locked =
                                            entry.owner_alive && !entry.is_current_session;
                                        let act = paint_recovery_card(
                                            ui,
                                            entry,
                                            now_unix,
                                            tag,
                                            tag_col,
                                            CardStyle {
                                                can_recover: !locked && !entry.is_current_session,
                                                can_delete: !locked,
                                                recover_disabled_tip: if entry.is_current_session {
                                                    "This is the auto-save for the currently open place"
                                                } else {
                                                    "In use by another running Rustudio window"
                                                },
                                                delete_label: "Remove",
                                                delete_tip: if locked {
                                                    "In use by another running Rustudio window"
                                                } else {
                                                    "Delete auto-save file"
                                                },
                                            },
                                        );
                                        if act.recover {
                                            open_entry = Some(entry.clone());
                                        }
                                        if act.delete {
                                            delete_idx = Some(idx);
                                        }
                                    }
                                });
                        }
                    },
                );

                // ---- Sticky Footer (50px, matches Experience Settings) ----
                let footer_inner = footer_rect.shrink2(egui::vec2(18.0, 10.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(footer_inner)
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    |ui| {
                        let snap_label = if is_saving { "Saving…" } else { "Save Snapshot" };
                        let snap_fill = if can_save_now {
                            theme::accent()
                        } else {
                            theme::panel_alt()
                        };
                        let snap_fg = if can_save_now {
                            theme::on_accent()
                        } else {
                            theme::text_dim()
                        };
                        let snap_btn = egui::Button::new(
                            RichText::new(snap_label).strong().size(12.5).color(snap_fg),
                        )
                        .fill(snap_fill)
                        .corner_radius(egui::CornerRadius::same(4))
                        .min_size(egui::vec2(114.0, 30.0));
                        if ui
                            .add_enabled(can_save_now, snap_btn)
                            .on_disabled_hover_text(if is_saving {
                                "An auto-save is currently being written"
                            } else {
                                "Available when an open place has unsaved local edits"
                            })
                            .clicked()
                        {
                            save_now_clicked = true;
                        }

                        ui.add_space(6.0);
                        let close_btn = egui::Button::new(
                            RichText::new("Close").size(12.5).color(theme::text()),
                        )
                        .fill(theme::panel_alt())
                        .stroke(egui::Stroke::new(1.0, theme::divider()))
                        .corner_radius(egui::CornerRadius::same(4))
                        .min_size(egui::vec2(76.0, 30.0));
                        if ui.add(close_btn).clicked() {
                            close_clicked = true;
                        }

                        ui.add_space(8.0);
                        ui.with_layout(
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                #[cfg(not(any(
                                    target_arch = "wasm32",
                                    target_os = "android"
                                )))]
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Open Auto Saves Folder ↗")
                                                .size(12.0)
                                                .color(theme::accent()),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text(self.autosave.root.display().to_string())
                                    .clicked()
                                {
                                    open_dir_clicked = true;
                                }
                            },
                        );
                    },
                );
            });

        if !open || close_clicked {
            self.autosave.browser_open = false;
        }
        if open_settings_clicked {
            self.ui.studio_settings.open_at("Studio?Auto-Recovery", false);
        }
        if open_dir_clicked {
            if let Err(err) = open_folder(&self.autosave.root) {
                self.error(format!("Could not open Auto Saves folder: {err}"));
            }
        }
        if save_now_clicked {
            self.trigger_autosave_now();
        }
        if refresh_clicked {
            self.autosave.refresh_browser();
        }
        if let Some(entry) = open_entry {
            self.autosave.browser_open = false;
            self.request(PendingAction::RecoverAutoSave(Box::new(entry)));
        } else if let Some(idx) = delete_idx {
            if idx < self.autosave.browser_entries.len() {
                let removed = self.autosave.browser_entries.remove(idx);
                if self
                    .autosave
                    .active_entry
                    .as_ref()
                    .is_some_and(|a| Some(a.id.as_str()) == removed.id())
                {
                    self.autosave.active_entry = None;
                    self.autosave.last_autosaved_rev = None;
                }
                self.autosave
                    .pending_recoveries
                    .retain(|e| e.data_path != removed.data_path);
                if self.autosave.pending_recoveries.is_empty() {
                    self.autosave.recovery_prompt_open = false;
                }
                delete_recovery_entry(&removed);
            }
        }
    }
}

// ------------------------------------------------------------------ UI widgets

struct CardStyle {
    can_recover: bool,
    can_delete: bool,
    recover_disabled_tip: &'static str,
    delete_label: &'static str,
    delete_tip: &'static str,
}

struct CardAction {
    recover: bool,
    delete: bool,
}

fn tag_badge(ui: &mut egui::Ui, label: &str, tint: egui::Color32) {
    egui::Frame::NONE
        .fill(tint.gamma_multiply(0.16))
        .corner_radius(egui::CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).size(10.5).strong().color(tint));
        });
}

fn status_tag_btn(ui: &mut egui::Ui, enabled: bool, interval_mins: u32) -> egui::Response {
    let (tint, label, tip) = if enabled {
        let tip = if interval_mins == 1 {
            "Auto-Recovery runs every 1 min — click to configure".to_string()
        } else {
            format!("Auto-Recovery runs every {interval_mins} min — click to configure")
        };
        (theme::success(), "Active", tip)
    } else {
        (
            theme::warn(),
            "Paused",
            "Auto-Recovery is off — click to configure in Studio Settings".to_string(),
        )
    };
    let resp = ui
        .add(
            egui::Button::new(RichText::new(label).size(10.5).strong().color(tint))
                .fill(tint.gamma_multiply(0.16))
                .stroke(egui::Stroke::NONE)
                .corner_radius(egui::CornerRadius::same(3))
                .min_size(egui::vec2(0.0, 19.0)),
        )
        .on_hover_text(tip);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn paint_recovery_card(
    ui: &mut egui::Ui,
    entry: &RecoveryEntry,
    now_unix: u64,
    badge_text: &str,
    badge_col: egui::Color32,
    style: CardStyle,
) -> CardAction {
    let mut act = CardAction {
        recover: false,
        delete: false,
    };

    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(egui::Stroke::new(1.0, theme::divider()))
        .corner_radius(egui::CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            let full_w = ui.available_width();
            ui.allocate_ui_with_layout(
                egui::vec2(full_w, 54.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    let del_fg = if style.can_delete {
                        theme::error()
                    } else {
                        theme::text_dim().gamma_multiply(0.5)
                    };
                    let del_btn = egui::Button::new(
                        RichText::new(style.delete_label).size(12.0).color(del_fg),
                    )
                    .fill(theme::panel_alt())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(egui::CornerRadius::same(4))
                    .min_size(egui::vec2(64.0, 26.0));
                    if ui
                        .add_enabled(style.can_delete, del_btn)
                        .on_hover_text(style.delete_tip)
                        .on_disabled_hover_text(style.delete_tip)
                        .clicked()
                    {
                        act.delete = true;
                    }

                    let rec_fill = if style.can_recover {
                        theme::accent()
                    } else {
                        theme::panel_alt()
                    };
                    let rec_fg = if style.can_recover {
                        theme::on_accent()
                    } else {
                        theme::text_dim()
                    };
                    let rec_btn = egui::Button::new(
                        RichText::new("Recover").strong().size(12.0).color(rec_fg),
                    )
                    .fill(rec_fill)
                    .corner_radius(egui::CornerRadius::same(4))
                    .min_size(egui::vec2(72.0, 26.0));
                    if ui
                        .add_enabled(style.can_recover, rec_btn)
                        .on_disabled_hover_text(style.recover_disabled_tip)
                        .clicked()
                    {
                        act.recover = true;
                    }

                    ui.add_space(6.0);

                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 7.0;
                                let title_max = (ui.available_width() - 96.0).max(80.0);
                                let font = egui::FontId::proportional(13.0);
                                let natural_w = ui
                                    .painter()
                                    .layout_no_wrap(entry.title.clone(), font, theme::text())
                                    .size()
                                    .x;
                                ui.scope(|ui| {
                                    ui.set_max_width(natural_w.min(title_max) + 4.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&entry.title)
                                                .size(13.0)
                                                .strong()
                                                .color(theme::text()),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&entry.title);
                                });
                                tag_badge(ui, badge_text, badge_col);
                            });

                            let src = entry.source_summary();
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&src)
                                        .size(11.5)
                                        .color(theme::text_dim()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&src);

                            let mut meta_line = format!(
                                "{} · {} · {}",
                                format_relative_age(now_unix, entry.saved_at_unix),
                                format_local_timestamp(entry.saved_at_unix),
                                format_bytes(entry.byte_size),
                            );
                            if let Some(n) = entry.instance_count {
                                meta_line.push_str(&format!(" · {n} instances"));
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(meta_line)
                                        .size(11.0)
                                        .color(theme::text_dim()),
                                )
                                .truncate(),
                            );
                        });
                    });
                },
            );
        });

    act
}

// ------------------------------------------------------------------ filesystem

fn kind_str(kind: DocKind) -> &'static str {
    match kind {
        DocKind::Place => "place",
        DocKind::Model => "model",
    }
}

fn parse_kind(s: &str, path: &Path) -> DocKind {
    match s {
        "model" => DocKind::Model,
        "place" => DocKind::Place,
        _ => match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("rbxm" | "rbxmx") => DocKind::Model,
            _ => DocKind::Place,
        },
    }
}

fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn is_safe_entry_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn meta_dir(root: &Path) -> PathBuf {
    root.join(META_DIR_NAME)
}

pub fn meta_path(root: &Path, id: &str) -> PathBuf {
    meta_dir(root).join(format!("{id}.json"))
}

fn sanitize_title_stem(title: &str) -> String {
    let trimmed = title.trim();
    let stem = trimmed
        .strip_suffix(".rbxlx")
        .or_else(|| trimmed.strip_suffix(".rbxl"))
        .or_else(|| trimmed.strip_suffix(".rbxmx"))
        .or_else(|| trimmed.strip_suffix(".rbxm"))
        .unwrap_or(trimmed);
    let mut out = String::with_capacity(stem.len().min(48));
    let mut prev_sep = false;
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "Untitled".to_string()
    } else {
        out
    }
}

fn now_unix_secs() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        (js_sys::Date::now() / 1000.0).max(0.0) as u64
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn write_autosave_save_snapshot(
    snapshot: rustudio_core::doc::SaveSnapshot,
    mut meta: RecoveryMeta,
    data_path: &Path,
    m_path: &Path,
) -> Result<RecoveryMeta, String> {
    meta.instance_count = snapshot.instance_count();
    let mut bytes = Vec::new();
    // Consumes and drops `snapshot` (releasing the CoW `WeakDom` Arc) before
    // any blocking disk write / `sync_data()`.
    snapshot
        .encode_binary(&mut bytes)
        .map_err(|e| format!("encode error: {e}"))?;
    write_autosave_bytes(&bytes, meta, data_path, m_path)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn write_autosave_snapshot(
    dom: &rbx_dom_weak::WeakDom,
    roots: &[rbx_dom_weak::types::Ref],
    meta: RecoveryMeta,
    data_path: &Path,
    m_path: &Path,
) -> Result<RecoveryMeta, String> {
    let mut bytes = Vec::new();
    rustudio_core::doc::binary_to_writer(&mut bytes, dom, roots)
        .map_err(|e| format!("encode error: {e}"))?;
    write_autosave_bytes(&bytes, meta, data_path, m_path)
}

#[cfg(not(target_arch = "wasm32"))]
fn write_autosave_bytes(
    bytes: &[u8],
    mut meta: RecoveryMeta,
    data_path: &Path,
    m_path: &Path,
) -> Result<RecoveryMeta, String> {
    meta.byte_size = bytes.len() as u64;
    meta.saved_at_unix = now_unix_secs();

    // Commit the data file FIRST, then the metadata sidecar, so a power failure
    // never leaves metadata referencing a missing/unwritten recovery file.
    atomic_write_file(data_path, bytes)?;
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| format!("serialize metadata: {e}"))?;
    atomic_write_file(m_path, &meta_bytes)?;
    Ok(meta)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn atomic_write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;

    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid path: {}", path.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("create dir {}: {e}", parent.display()))?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = parent.join(format!(".tmp-{pid}-{seq}"));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {err}", path.display()));
    }

    if let Err(err) = std::fs::rename(&tmp, path) {
        // On Windows, `rename` fails if the destination already exists.
        #[cfg(windows)]
        {
            let _ = std::fs::remove_file(path);
            if let Err(err2) = std::fs::rename(&tmp, path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("replace {}: {err2}", path.display()));
            }
            return Ok(());
        }
        #[cfg(not(windows))]
        {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("replace {}: {err}", path.display()));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn remove_entry_files(root: &Path, meta: &RecoveryMeta) {
    if is_safe_file_name(&meta.file_name) {
        let _ = std::fs::remove_file(root.join(&meta.file_name));
    }
    if is_safe_entry_id(&meta.id) {
        let _ = std::fs::remove_file(meta_path(root, &meta.id));
    }
}

pub fn delete_recovery_entry(entry: &RecoveryEntry) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = std::fs::remove_file(&entry.data_path);
        if let Some(mp) = &entry.meta_path {
            let _ = std::fs::remove_file(mp);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = entry;
    }
}

pub fn mark_entry_dismissed(root: &Path, entry: &RecoveryEntry) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(mut meta) = entry.meta.clone() {
            if is_safe_entry_id(&meta.id) {
                meta.dismissed = true;
                if let Ok(json) = serde_json::to_vec_pretty(&meta) {
                    let _ = atomic_write_file(&meta_path(root, &meta.id), &json);
                }
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (root, entry);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn clean_stale_temps(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(rest) = s.strip_prefix(".tmp-") else {
            continue;
        };
        let pid_dead = rest
            .split('-')
            .next()
            .and_then(|p| p.parse::<u32>().ok())
            .is_some_and(|pid| pid != std::process::id() && !rustudio_core::platform::process_alive(pid));
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age.as_secs() > STALE_TMP_SECS);
        if pid_dead || old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Scans `root` for recovery entries, cleans up stale temp files and orphan
/// metadata, prunes expired dismissed entries, and returns entries sorted
/// newest first.
#[cfg(not(target_arch = "wasm32"))]
pub fn scan_and_clean_dir(root: &Path, current_active_id: Option<&str>) -> Vec<RecoveryEntry> {
    let mdir = meta_dir(root);
    clean_stale_temps(root);
    clean_stale_temps(&mdir);

    let now = now_unix_secs();
    let mut entries: Vec<RecoveryEntry> = Vec::new();
    let mut tracked_files: HashSet<String> = HashSet::new();

    if let Ok(rd) = std::fs::read_dir(&mdir) {
        for item in rd.flatten() {
            let mp = item.path();
            if mp.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read(&mp) else { continue };
            let Ok(meta) = serde_json::from_slice::<RecoveryMeta>(&raw) else {
                // Corrupt metadata file: leave data files alone, drop broken json.
                let _ = std::fs::remove_file(&mp);
                continue;
            };
            if meta.version != META_VERSION
                || !is_safe_file_name(&meta.file_name)
                || !is_safe_entry_id(&meta.id)
            {
                let _ = std::fs::remove_file(&mp);
                continue;
            }
            let dp = root.join(&meta.file_name);
            let Ok(fs_meta) = std::fs::metadata(&dp) else {
                // Data file was removed externally: clean up orphan metadata.
                let _ = std::fs::remove_file(&mp);
                continue;
            };
            if !fs_meta.is_file() || fs_meta.len() == 0 {
                let _ = std::fs::remove_file(&dp);
                let _ = std::fs::remove_file(&mp);
                continue;
            }
            let is_current_session = current_active_id == Some(meta.id.as_str());
            let owner_alive = is_current_session || rustudio_core::platform::process_alive(meta.pid);

            // Prune expired dismissed entries whose owner is dead.
            if meta.dismissed
                && !owner_alive
                && now.saturating_sub(meta.saved_at_unix) > DISMISSED_RETENTION_SECS
            {
                let _ = std::fs::remove_file(&dp);
                let _ = std::fs::remove_file(&mp);
                continue;
            }

            tracked_files.insert(meta.file_name.clone());
            let kind = parse_kind(&meta.kind, &dp);
            let saved_at_unix = if meta.saved_at_unix > 0 {
                meta.saved_at_unix
            } else {
                file_mtime_unix(&fs_meta)
            };
            let byte_size = fs_meta.len();
            let title = if meta.title.is_empty() {
                meta.file_name.clone()
            } else {
                meta.title.clone()
            };
            let instance_count = (meta.instance_count > 0).then_some(meta.instance_count);
            let dismissed = meta.dismissed;
            entries.push(RecoveryEntry {
                data_path: dp,
                meta_path: Some(mp),
                meta: Some(meta),
                title,
                kind,
                saved_at_unix,
                byte_size,
                instance_count,
                owner_alive,
                is_current_session,
                dismissed,
            });
        }
    }

    // Cap total dismissed dead-PID entries (keep newest `MAX_DISMISSED_ENTRIES`).
    entries.sort_by(|a, b| b.saved_at_unix.cmp(&a.saved_at_unix));
    let mut dismissed_seen = 0usize;
    entries.retain(|e| {
        if e.dismissed && !e.owner_alive && e.meta.is_some() {
            dismissed_seen += 1;
            if dismissed_seen > MAX_DISMISSED_ENTRIES {
                delete_recovery_entry(e);
                return false;
            }
        }
        true
    });

    // Also surface any raw `.rbxl` / `.rbxlx` / `.rbxm` / `.rbxmx` files in
    // `AutoSaves/` that lack a metadata sidecar (shown in browser, never
    // auto-prompted on startup).
    if let Ok(rd) = std::fs::read_dir(root) {
        for item in rd.flatten() {
            let dp = item.path();
            let Some(name) = dp.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') || tracked_files.contains(&name) {
                continue;
            }
            let ext = dp
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            if !matches!(ext.as_deref(), Some("rbxl" | "rbxlx" | "rbxm" | "rbxmx")) {
                continue;
            }
            let Ok(fs_meta) = item.metadata() else {
                continue;
            };
            if !fs_meta.is_file() || fs_meta.len() == 0 {
                continue;
            }
            let kind = parse_kind("", &dp);
            entries.push(RecoveryEntry {
                data_path: dp,
                meta_path: None,
                meta: None,
                title: name,
                kind,
                saved_at_unix: file_mtime_unix(&fs_meta),
                byte_size: fs_meta.len(),
                instance_count: None,
                owner_alive: false,
                is_current_session: false,
                dismissed: true,
            });
        }
    }

    entries.sort_by(|a, b| b.saved_at_unix.cmp(&a.saved_at_unix));
    entries
}

#[cfg(not(target_arch = "wasm32"))]
fn file_mtime_unix(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ------------------------------------------------------------------ formatting

fn format_bytes(n: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    if n >= MIB {
        format!("{:.1} MB", n as f64 / MIB as f64)
    } else if n >= KIB {
        format!("{:.1} KB", n as f64 / KIB as f64)
    } else {
        format!("{n} B")
    }
}

fn format_relative_age(now_unix: u64, saved_unix: u64) -> String {
    let diff = now_unix.saturating_sub(saved_unix);
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        let m = diff / 60;
        if m == 1 {
            "1 min ago".to_string()
        } else {
            format!("{m} min ago")
        }
    } else if diff < 86400 {
        let h = diff / 3600;
        if h == 1 {
            "1 hr ago".to_string()
        } else {
            format!("{h} hr ago")
        }
    } else {
        let d = diff / 86400;
        if d == 1 {
            "1 day ago".to_string()
        } else {
            format!("{d} days ago")
        }
    }
}

fn format_local_timestamp(unix: u64) -> String {
    use chrono::{Local, TimeZone};
    let Ok(secs) = i64::try_from(unix) else {
        return String::new();
    };
    match Local.timestamp_opt(secs, 0).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => String::new(),
    }
}

// ----------------------------------------------------------------------- tests

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Variant;

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustudio_autosave_test_{tag}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_doc_with_part(name: &str) -> Document {
        let mut doc = Document::new_place();
        doc.title = "Castle.rbxl".into();
        doc.path = Some(PathBuf::from("/tmp/Castle.rbxl"));
        let ws = doc.workspace().expect("workspace");
        let builder = rbx_dom_weak::InstanceBuilder::new("Part")
            .with_name(name)
            .with_property("Anchored", Variant::Bool(true));
        doc.insert(ws, builder);
        doc
    }

    #[test]
    fn snapshot_write_and_roundtrip_preserves_dom_and_metadata() {
        let dir = temp_dir("roundtrip");
        let doc = sample_doc_with_part("AutosavedTower");
        let (dom, roots) = doc.save_snapshot();
        let meta = RecoveryMeta {
            version: META_VERSION,
            id: "dead-session-1".into(),
            pid: 999_999_991, // dead PID
            file_name: "Castle_AutoRecovery_test.rbxl".into(),
            title: doc.title.clone(),
            kind: "place".into(),
            original_path: doc.path.clone(),
            cloud: None,
            project_file: None,
            saved_at_unix: now_unix_secs(),
            revision: doc.revision,
            instance_count: dom.descendants().count(),
            byte_size: 0,
            dismissed: false,
        };
        let dp = dir.join(&meta.file_name);
        let mp = meta_path(&dir, &meta.id);
        let written = write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).expect("write snapshot");
        assert!(written.byte_size > 0);
        assert!(dp.is_file());
        assert!(mp.is_file());

        // Startup scan finds the dead-PID entry as recoverable.
        let st = AutoSaveState::with_dir(dir.clone(), true);
        assert!(st.recovery_prompt_open);
        assert_eq!(st.pending_recoveries.len(), 1);
        let entry = &st.pending_recoveries[0];
        assert_eq!(entry.title, "Castle.rbxl");
        assert_eq!(entry.original_path(), Some(Path::new("/tmp/Castle.rbxl")));
        assert!(!entry.owner_alive);

        // Recovered binary `.rbxl` decodes back with our inserted Part intact.
        let mut recovered = Document::open(&entry.data_path).expect("open recovered rbxl");
        recovered.mark_dirty();
        assert!(recovered.dirty());
        let ws = recovered.workspace().expect("workspace");
        assert!(recovered.find_named(ws, "AutosavedTower").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_pid_entry_is_not_prompted_for_recovery() {
        let dir = temp_dir("live_pid");
        let doc = sample_doc_with_part("LivePart");
        let (dom, roots) = doc.save_snapshot();
        let meta = RecoveryMeta {
            version: META_VERSION,
            id: "live-session-1".into(),
            pid: std::process::id(),
            file_name: "Live_AutoRecovery.rbxl".into(),
            title: "Live.rbxl".into(),
            kind: "place".into(),
            original_path: None,
            cloud: None,
            project_file: None,
            saved_at_unix: now_unix_secs(),
            revision: doc.revision,
            instance_count: dom.descendants().count(),
            byte_size: 0,
            dismissed: false,
        };
        let dp = dir.join(&meta.file_name);
        let mp = meta_path(&dir, &meta.id);
        write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

        let st = AutoSaveState::with_dir(dir.clone(), true);
        assert!(!st.recovery_prompt_open);
        assert!(st.pending_recoveries.is_empty());

        // Still visible in the browser, marked as owned by a live process.
        let all = scan_and_clean_dir(&dir, None);
        assert_eq!(all.len(), 1);
        assert!(all[0].owner_alive);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dismissed_entry_skips_startup_prompt_but_stays_in_browser() {
        let dir = temp_dir("dismissed");
        let doc = sample_doc_with_part("KeptPart");
        let (dom, roots) = doc.save_snapshot();
        let meta = RecoveryMeta {
            version: META_VERSION,
            id: "dead-dismissed-1".into(),
            pid: 999_999_992,
            file_name: "Kept_AutoRecovery.rbxl".into(),
            title: "Kept.rbxl".into(),
            kind: "place".into(),
            original_path: None,
            cloud: None,
            project_file: None,
            saved_at_unix: now_unix_secs(),
            revision: doc.revision,
            instance_count: dom.descendants().count(),
            byte_size: 0,
            dismissed: false,
        };
        let dp = dir.join(&meta.file_name);
        let mp = meta_path(&dir, &meta.id);
        write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

        let st = AutoSaveState::with_dir(dir.clone(), true);
        assert_eq!(st.pending_recoveries.len(), 1);
        mark_entry_dismissed(&dir, &st.pending_recoveries[0]);

        // Next launch: no startup prompt, but file remains browsable.
        let st2 = AutoSaveState::with_dir(dir.clone(), true);
        assert!(!st2.recovery_prompt_open);
        assert!(st2.pending_recoveries.is_empty());
        let all = scan_and_clean_dir(&dir, None);
        assert_eq!(all.len(), 1);
        assert!(all[0].dismissed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleans_orphan_meta_and_stale_tmp_files() {
        let dir = temp_dir("cleanup");
        let mdir = meta_dir(&dir);
        std::fs::create_dir_all(&mdir).unwrap();

        // Orphan metadata pointing to a missing data file.
        let orphan = RecoveryMeta {
            version: META_VERSION,
            id: "orphan-1".into(),
            pid: 999_999_993,
            file_name: "Missing.rbxl".into(),
            title: "Missing.rbxl".into(),
            kind: "place".into(),
            original_path: None,
            cloud: None,
            project_file: None,
            saved_at_unix: now_unix_secs(),
            revision: 1,
            instance_count: 10,
            byte_size: 123,
            dismissed: false,
        };
        let orphan_mp = meta_path(&dir, &orphan.id);
        atomic_write_file(&orphan_mp, &serde_json::to_vec(&orphan).unwrap()).unwrap();

        // Stale temp file from a dead PID.
        let stale_tmp = dir.join(".tmp-999999994-1");
        std::fs::write(&stale_tmp, b"partial").unwrap();

        let entries = scan_and_clean_dir(&dir, None);
        assert!(entries.is_empty());
        assert!(!orphan_mp.exists());
        assert!(!stale_tmp.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_recovered_updates_pid_and_manual_save_removes_files() {
        let dir = temp_dir("adopt");
        let doc = sample_doc_with_part("AdoptPart");
        let (dom, roots) = doc.save_snapshot();
        let meta = RecoveryMeta {
            version: META_VERSION,
            id: "dead-adopt-1".into(),
            pid: 999_999_995,
            file_name: "Adopt_AutoRecovery.rbxl".into(),
            title: "Adopt.rbxl".into(),
            kind: "place".into(),
            original_path: Some(PathBuf::from("/tmp/Adopt.rbxl")),
            cloud: None,
            project_file: None,
            saved_at_unix: now_unix_secs(),
            revision: 3,
            instance_count: dom.descendants().count(),
            byte_size: 0,
            dismissed: false,
        };
        let dp = dir.join(&meta.file_name);
        let mp = meta_path(&dir, &meta.id);
        write_autosave_snapshot(&dom, &roots, meta, &dp, &mp).unwrap();

        let mut st = AutoSaveState::with_dir(dir.clone(), true);
        let entry = st.pending_recoveries[0].clone();
        st.adopt_recovered(42, 1, &entry);
        assert!(!st.recovery_prompt_open);
        assert!(dp.exists());
        assert!(mp.exists());

        // Adopted metadata now belongs to the current PID.
        let reread: RecoveryMeta =
            serde_json::from_slice(&std::fs::read(&mp).unwrap()).unwrap();
        assert_eq!(reread.pid, std::process::id());

        // Manual save cleans up the recovery files.
        st.on_manual_save(42);
        assert!(!dp.exists());
        assert!(!mp.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_title_stem_handles_extensions_and_special_chars() {
        assert_eq!(sanitize_title_stem("My Cool Place.rbxl"), "My_Cool_Place");
        assert_eq!(sanitize_title_stem("foo/bar:baz?.rbxlx"), "foo_bar_baz");
        assert_eq!(sanitize_title_stem("   "), "Untitled");
    }
}
