//! Rustudio's built-in MCP server (round 19): an AI agent drives a window
//! that is already open — edit mode, Play, a live Team Create session —
//! without restarting it.
//!
//! - **Transport** (server.rs): Streamable HTTP on 127.0.0.1, a bearer
//!   token, one port per window (44755 and up). `rustudio mcp` (bridge.rs)
//!   is a stdio server that finds the open windows (sessions.rs) and
//!   forwards to one, for clients that start their servers themselves.
//! - **Tools** (tools.rs, exec.rs): the place tree, properties, scripts,
//!   Luau with return values in the edit / server / client DataModels,
//!   projects and models applied, plugins loaded at runtime, Play / Stop and
//!   input, screenshots, Output with a cursor, place files, Team Create
//!   status / drafts / waiting.
//! - **Safety**: localhost only, the token, tool groups the person turns
//!   on in the panel (live Team Create writes off by default), optional
//!   confirmation in the editor, and errors rather than partial writes.
//! - **UI** (ui.rs): the MCP button beside Collaborate (status at a glance)
//!   and its panel; the settings persist (settings.rs).
//!
//! Calls arrive on connection threads and run on the UI thread between
//! frames (`Editor::mcp_tick`, at the end of every frame, or from the event
//! loop while the window is hidden and gets no frames): most answer at once,
//! the rest (yielding Luau, Play, screenshots, loads, waits) are polled each
//! tick until done.

#[cfg(not(target_arch = "wasm32"))]
pub mod bridge;
mod bee;
mod exec;
#[cfg(not(target_arch = "wasm32"))]
pub mod native_relay;
#[cfg(not(target_arch = "wasm32"))]
pub mod project_apply;
pub mod server;
#[cfg(not(target_arch = "wasm32"))]
pub mod sessions;
pub mod settings;
pub mod tools;
pub mod tree;
pub mod ui;
#[cfg(target_arch = "wasm32")]
pub mod web_transport;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub use native_relay as web_transport;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rustudio_core::log::{Level, LogLine};
use rustudio_core::time::{Duration, Instant};
use serde_json::{json, Value as J};

#[cfg(not(target_arch = "wasm32"))]
use server::{Server, Shared};
use server::{Job, ReplySink, ToolResult};
use settings::{Confirm, Group, McpSettings};

/// Calls kept in the activity log.
const ACTIVITY: usize = 200;
/// Output lines kept for read_output.
const OUTPUT_KEEP: usize = 20_000;
/// How long a call waits for the person to allow it.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

/// Cuts `s` to at most `max` bytes on a character boundary and marks the cut.
/// `String::truncate` panics when the index falls inside a multi-byte character
/// (Thai, emoji), which tool arguments and results are full of.
pub(crate) fn clip_text(s: &mut String, max: usize) {
    if s.len() > max {
        s.truncate(s.floor_char_boundary(max));
        s.push('…');
    }
}

/// One call in the activity log.
pub struct Activity {
    pub id: u64,
    pub at: String,
    pub client: String,
    pub tool: String,
    pub args: String,
    /// None while running or waiting for the person.
    pub ok: Option<bool>,
    pub result: String,
    pub started: Instant,
    pub ms: Option<u128>,
}

/// A stored Output line with its cursor.
pub struct OutLine {
    pub seq: u64,
    pub at: String,
    pub level: Level,
    /// "print", "info", "warn" or "error", as the Output panel colours it.
    pub kind: &'static str,
    pub text: String,
}

/// The Output panel's lines with stable sequence numbers (the panel's own
/// list is trimmed and cleared).
#[derive(Default)]
pub struct OutputMirror {
    pub lines: VecDeque<OutLine>,
    pub next: u64,
    /// Lines of the game log consumed, counting trimmed ones.
    seen: usize,
    last: Option<(String, String)>,
}

impl OutputMirror {
    pub fn sync(&mut self, log: &[LogLine], drained: usize) {
        let rel = self.seen.checked_sub(drained);
        let follows = rel.is_some_and(|rel| {
            rel <= log.len() && (rel == 0 || self.last.as_ref().is_some_and(|(at, t)| log[rel - 1].at == *at && log[rel - 1].text == *t))
        });
        // Cleared (or trimmed past what was seen): everything there is new.
        let start = if follows { rel.unwrap_or(0) } else { 0 };
        for l in &log[start..] {
            let kind = match crate::output_panel::parse(l).kind {
                crate::output_panel::Kind::Print => "print",
                crate::output_panel::Kind::Info => "info",
                crate::output_panel::Kind::Warn => "warn",
                crate::output_panel::Kind::Error => "error",
                crate::output_panel::Kind::System => "system",
            };
            self.lines.push_back(OutLine { seq: self.next, at: l.at.clone(), level: l.level, kind, text: l.text.clone() });
            self.next += 1;
        }
        while self.lines.len() > OUTPUT_KEEP {
            self.lines.pop_front();
        }
        self.seen = drained + log.len();
        self.last = log.last().map(|l| (l.at.clone(), l.text.clone()));
    }

    /// Lines from `seq` on.
    pub fn since(&self, seq: u64) -> impl Iterator<Item = &OutLine> {
        let first = self.lines.front().map_or(0, |l| l.seq);
        let skip = seq.saturating_sub(first) as usize;
        self.lines.iter().skip(skip)
    }

    pub fn text_since(&self, seq: u64, max: usize) -> Vec<String> {
        let mut v: Vec<String> = self.since(seq).map(|l| l.text.clone()).collect();
        if v.len() > max {
            let cut = v.len() - max;
            v.drain(..cut);
            v.insert(0, format!("… {cut} earlier lines"));
        }
        v
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct UploadMeta {
    pub display_name: String,
    pub description: String,
    pub asset_type: &'static str,
    pub kind: crate::asset_manager::AssetKind,
    pub group_id: Option<u64>,
    pub user_id: u64,
    pub updated: bool,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct BatchUploadEntry {
    pub file: PathBuf,
    pub display_name: String,
    pub description: String,
    pub asset_type: &'static str,
    pub kind: crate::asset_manager::AssetKind,
    pub updated: bool,
    pub ms: u128,
    pub result: Result<rustudio_account::cloud::UploadedAsset, String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct BatchUploadOutcome {
    pub entries: Vec<BatchUploadEntry>,
    pub skipped: Vec<String>,
    pub elapsed_s: f64,
    pub group_id: Option<u64>,
    pub user_id: u64,
    pub manifest_path: Option<PathBuf>,
}

/// Restores the global profiler and Luau script profiler settings when an MCP
/// capture finishes, times out, or is cancelled.
pub(crate) struct ProfileGuard {
    active: bool,
    prev_cfg: rustudio_core::profiler::Config,
    was_paused: bool,
    scripts_changed: bool,
    prev_script_live: bool,
    prev_script_recording: bool,
    prev_script_exact: bool,
    prev_sample_hz: u32,
}

impl ProfileGuard {
    pub(crate) fn new(
        prev_cfg: rustudio_core::profiler::Config,
        was_paused: bool,
        scripts_changed: bool,
        prev_script_live: bool,
        prev_script_recording: bool,
        prev_script_exact: bool,
        prev_sample_hz: u32,
    ) -> Self {
        Self {
            active: true,
            prev_cfg,
            was_paused,
            scripts_changed,
            prev_script_live,
            prev_script_recording,
            prev_script_exact,
            prev_sample_hz,
        }
    }

    pub(crate) fn restore(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if self.scripts_changed {
            if !self.prev_script_recording {
                rustudio_engine::script_profiler::stop_recording();
            }
            rustudio_engine::script_profiler::set_exact(self.prev_script_exact);
            rustudio_engine::script_profiler::set_live(self.prev_script_live);
            rustudio_engine::script_profiler::set_sample_hz(self.prev_sample_hz);
        }
        rustudio_core::profiler::set_config(self.prev_cfg.clone());
        if self.was_paused {
            rustudio_core::profiler::pause();
        } else {
            rustudio_core::profiler::resume();
        }
        rustudio_core::profiler::disable();
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

pub(crate) enum Op {
    /// Luau running; `side` None = the edit DataModel.
    /// `done`: the outcome and frames since (prints arrive a frame or two later).
    Eval { side: Option<rustudio_engine::runtime::Side>, id: u64, out_from: u64, done: Option<(J, u32)> },
    Shot {
        save: Option<PathBuf>,
        requested: bool,
        settled: bool,
        asked: Instant,
        #[cfg(target_arch = "wasm32")]
        readback: Option<Receiver<Result<(u32, u32, Vec<u8>), String>>>,
    },
    Play { want: bool },
    Input { until: f32 },
    /// A place opening (live: a Team Create join).
    Load { live: bool, frames: u32 },
    /// `failed_before`: the session's sync_failed when the wait began.
    TcWait { quiet: f32, out_from: u64, failed_before: bool },
    /// Asset upload running on a background thread.
    #[cfg(not(target_arch = "wasm32"))]
    Upload { rx: Receiver<Result<rustudio_account::cloud::UploadedAsset, String>>, meta: UploadMeta },
    /// Batch asset upload running in a worker pool on background threads.
    #[cfg(not(target_arch = "wasm32"))]
    UploadBatch { rx: Receiver<BatchUploadOutcome> },
    /// Live MicroProfiler + optional Script Profiler recording.
    Profile {
        started: Instant,
        duration: Duration,
        top: usize,
        spikes: usize,
        save_path: Option<PathBuf>,
        capture_scripts: bool,
        guard: ProfileGuard,
    },
    /// One-shot Pixel Path Inspector capture.
    PixelInspect {
        uv: [f32; 2],
        include_shader_probe: bool,
        requested: bool,
        start_seq: u64,
    },
}

pub(crate) struct Pending {
    pub reply: ReplySink,
    pub act: u64,
    pub op: Op,
    pub deadline: Instant,
}

pub struct Mcp {
    pub settings: McpSettings,
    /// Where the settings are kept (None: this run doesn't keep them).
    #[cfg(not(target_arch = "wasm32"))]
    settings_file: Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) server: Option<Server>,
    #[cfg(not(target_arch = "wasm32"))]
    shared: Arc<Mutex<Shared>>,
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    pub(crate) web: Option<web_transport::WebTransport>,
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    pub(crate) auth_requests: VecDeque<web_transport::PendingAuth>,
    /// Why the server isn't listening (port taken, …).
    pub error: Option<String>,
    pub activity: VecDeque<Activity>,
    pub(crate) pending: Vec<Pending>,
    /// Calls waiting for the person: (job, activity id, asked at).
    pub(crate) confirm: VecDeque<(Job, u64, Instant)>,
    pub panel_open: bool,
    pub tab: ui::Tab,
    pub output: OutputMirror,
    next_id: u64,
    /// The person allowed every call until the window closes.
    pub allow_all: bool,
    started: bool,
    /// `RUSTUDIO_MCP=<port>`: on for this run whatever the settings say.
    pub(crate) env_port: Option<u16>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_file: Option<PathBuf>,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_json: String,
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    session_t: Option<Instant>,
    /// (document id, revision) and when it last changed: edits reach a live
    /// server the frame the document changes, so this is when the last one
    /// was sent.
    pub(crate) doc_rev: (u64, u64, Instant),
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            settings: McpSettings::default(),
            #[cfg(not(target_arch = "wasm32"))]
            settings_file: None,
            #[cfg(not(target_arch = "wasm32"))]
            server: None,
            #[cfg(not(target_arch = "wasm32"))]
            shared: Arc::new(Mutex::new(Shared::default())),
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            web: None,
            #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
            auth_requests: VecDeque::new(),
            error: None,
            activity: VecDeque::new(),
            pending: Vec::new(),
            confirm: VecDeque::new(),
            panel_open: false,
            tab: ui::Tab::Settings,
            output: OutputMirror::default(),
            next_id: 1,
            allow_all: false,
            started: false,
            env_port: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_file: None,
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_json: String::new(),
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            session_t: None,
            doc_rev: (0, 0, Instant::now()),
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if let Some(f) = self.session_file.take() {
            let _ = std::fs::remove_file(f);
        }
    }
}

impl Mcp {
    /// Reads the settings (once, at the first frame). `keep`: this run keeps
    /// settings (a person's run, not a test).
    fn init(&mut self, keep: bool) {
        if self.started {
            return;
        }
        self.started = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let file = if keep || std::env::var_os("RUSTUDIO_MCP_SETTINGS").is_some() { settings::path() } else { None };
            self.settings = McpSettings::load(file.as_deref());
            // A token made now is kept, so the snippet stays valid.
            if let Some(f) = &file {
                if !f.exists() {
                    let _ = self.settings.save(f);
                }
            }
            self.settings_file = file;
            self.env_port = std::env::var("RUSTUDIO_MCP").ok().and_then(|v| match v.trim() {
                "" | "0" => None,
                "1" => Some(self.settings.port),
                p => p.parse().ok(),
            });
            // RUSTUDIO_MCP_PANEL=1 | settings | connect | activity: the panel
            // open from the start, on that page (screenshots).
            if let Ok(v) = std::env::var("RUSTUDIO_MCP_PANEL") {
                self.panel_open = !v.is_empty() && v != "0";
                self.tab = match v.as_str() {
                    "permissions" => ui::Tab::Permissions,
                    "connect" => ui::Tab::Connect,
                    "activity" => ui::Tab::Activity,
                    _ => ui::Tab::Settings,
                };
            }
            if let Ok(t) = std::env::var("RUSTUDIO_MCP_TOKEN") {
                if !t.is_empty() {
                    self.settings.token = t;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = keep;
            self.settings = McpSettings::load(None);
            let _ = self.settings.save_web();
            // Support `?mcp=1` or `?mcp_panel=1` URL query params for local testing.
            if let Some(search) = web_sys::window().and_then(|w| w.location().search().ok()) {
                for pair in search.trim_start_matches('?').split('&') {
                    if pair == "mcp=1" || pair == "mcp=true" {
                        self.settings.enabled = true;
                    } else if let Some(p) = pair.strip_prefix("mcp_panel=") {
                        self.panel_open = !p.is_empty() && p != "0";
                        self.tab = match p {
                            "permissions" => ui::Tab::Permissions,
                            "connect" => ui::Tab::Connect,
                            "activity" => ui::Tab::Activity,
                            _ => ui::Tab::Settings,
                        };
                    } else if let Some(tok) = pair.strip_prefix("mcp_token=") {
                        if !tok.is_empty() {
                            self.settings.token = tok.to_string();
                        }
                    } else if let Some(sid) = pair.strip_prefix("mcp_session=") {
                        if sid.len() >= 8 {
                            self.settings.session_id = sid.to_string();
                        }
                    }
                }
            }
        }
    }

    pub fn wanted(&self) -> bool {
        self.settings.enabled || self.env_port.is_some()
    }

    /// True when MCP has an active transport or pending work that should keep
    /// being serviced while the window is hidden or Android is suspended.
    pub fn is_background_active(&self) -> bool {
        if self.wanted() || !self.pending.is_empty() || !self.confirm.is_empty() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.server.is_some() {
            return true;
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if self.web.is_some() || !self.auth_requests.is_empty() {
            return true;
        }
        false
    }

    /// True when MCP has incoming jobs or in-flight ops that should be ticked
    /// immediately rather than waiting for the idle background poll cadence.
    pub fn has_urgent_work(&self) -> bool {
        if !self.pending.is_empty() {
            return true;
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if self.web.as_ref().is_some_and(|w| w.has_pending_work()) {
            return true;
        }
        false
    }

    /// Saves the settings (when this run keeps them).
    pub fn save_settings(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(f) = &self.settings_file {
            if let Err(e) = self.settings.save(f) {
                self.error = Some(format!("Could not save the MCP settings: {e}"));
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self.settings.save_web();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn port(&self) -> Option<u16> {
        self.server.as_ref().map(|s| s.port)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn port(&self) -> Option<u16> {
        None
    }

    /// Local loopback Streamable HTTP URL (`http://127.0.0.1:<port>/mcp`),
    /// available on desktop, Android, and iOS (for Termux, local Android AI
    /// clients, or PC via `adb forward`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn local_url(&self) -> String {
        let p = self.port().unwrap_or(self.env_port.unwrap_or(self.settings.port));
        format!("http://127.0.0.1:{p}/mcp")
    }

    pub fn url(&self) -> Option<String> {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            self.port().map(|p| format!("http://127.0.0.1:{p}/mcp"))
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.web
                .as_ref()
                .and_then(|w| w.mcp_url())
                .or_else(|| Some(web_transport::fallback_mcp_url(&self.settings.session_id)))
        }
    }

    pub fn clients(&self) -> Vec<server::ClientInfo> {
        let mut out = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(s) = self.shared.lock() {
            out.extend(s.connected());
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if let Some(w) = &self.web {
            out.extend(w.clients());
        }
        out
    }

    /// Reconnects the mobile cloud relay immediately after returning from background.
    pub fn on_resumed(&self) {
        #[cfg(any(target_os = "ios", target_os = "android"))]
        if let Some(w) = &self.web {
            w.on_resumed();
        }
    }

    fn deliver_reply(&self, reply: ReplySink, r: ToolResult) {
        match reply {
            #[cfg(not(target_arch = "wasm32"))]
            ReplySink::Channel(tx) => {
                let _ = tx.send(r);
            }
            ReplySink::Web { req_id, rpc_id } => {
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                if let Some(w) = &self.web {
                    w.send_tool_result(&req_id, &rpc_id, &r);
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                let _ = (req_id, rpc_id, r);
            }
        }
    }

    /// Starts or stops the local `127.0.0.1` HTTP server to match the settings.
    #[cfg(not(target_arch = "wasm32"))]
    fn sync_server(&mut self, ctx: &egui::Context) {
        let want = self.wanted();
        let port = self.env_port.unwrap_or(self.settings.port);
        {
            let mut s = self.shared.lock().unwrap();
            s.token = self.settings.token.clone();
            s.require_token = self.settings.require_token;
            s.ctx = Some(ctx.clone());
        }
        // A port change restarts it.
        if self.server.as_ref().is_some_and(|s| !(port..port.saturating_add(settings::PORT_TRIES)).contains(&s.port)) {
            self.server = None;
            self.shared.lock().unwrap().clients.clear();
        }
        if want && self.server.is_none() && self.error.is_none() {
            match Server::start(port, settings::PORT_TRIES, self.shared.clone()) {
                Ok(s) => {
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    {
                        self.error = None;
                    }
                    self.server = Some(s);
                }
                Err(e) => {
                    #[cfg(any(target_os = "ios", target_os = "android"))]
                    log::warn!(target: "rustudio::mcp", "local 127.0.0.1 MCP bind failed: {e}");
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    {
                        self.error = Some(e);
                    }
                }
            }
        } else if !want && self.server.is_some() {
            self.stop_server();
        }
        if !want {
            self.error = None;
        }
    }

    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    fn sync_server_web(&mut self, ctx: &egui::Context, info: &J) {
        let want = self.wanted();
        if self
            .web
            .as_ref()
            .is_some_and(|w| w.session_id() != self.settings.session_id)
        {
            self.stop_server();
        }
        if want && self.web.is_none() && self.error.is_none() {
            self.web = Some(web_transport::WebTransport::start(
                self.settings.session_id.clone(),
                self.settings.token.clone(),
                self.settings.require_token,
                info.clone(),
                ctx.clone(),
            ));
        } else if !want && self.web.is_some() {
            self.stop_server();
        }
        if let Some(w) = &mut self.web {
            w.sync_settings(&self.settings.token, self.settings.require_token, info, ctx);
            w.tick(ctx);
            if let web_transport::WebState::Error(e) = w.state() {
                self.error = Some(e);
            } else {
                self.error = None;
            }
        }
        if !want {
            self.error = None;
        }
    }

    fn stop_server(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.server = None;
            self.shared.lock().unwrap().clients.clear();
        }
        // Calls still queued or running get an answer.
        let pending = std::mem::take(&mut self.pending);
        for p in pending {
            self.deliver_reply(p.reply, ToolResult::error("rustudio's MCP server was turned off"));
        }
        let confirm = std::mem::take(&mut self.confirm);
        for (job, _, _) in confirm {
            self.deliver_reply(job.reply, ToolResult::error("rustudio's MCP server was turned off"));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.auth_requests.clear();
            self.web = None;
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            if let Some(f) = self.session_file.take() {
                let _ = std::fs::remove_file(f);
            }
            self.session_json.clear();
        }
    }

    /// Retries listening after an error (the panel's button, a port change).
    pub fn retry(&mut self) {
        self.error = None;
        self.stop_server();
    }

    fn log_start(&mut self, job: &Job) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let mut args = job.args.to_string();
        clip_text(&mut args, 300);
        self.activity.push_front(Activity {
            id,
            at: chrono::Local::now().format("%H:%M:%S").to_string(),
            client: job.client.clone(),
            tool: job.tool.clone(),
            args,
            ok: None,
            result: String::new(),
            started: Instant::now(),
            ms: None,
        });
        self.activity.truncate(ACTIVITY);
        id
    }

    pub(crate) fn log_end(&mut self, id: u64, r: &ToolResult) {
        if let Some(a) = self.activity.iter_mut().find(|a| a.id == id) {
            a.ok = Some(!r.is_error);
            let mut s = r.summary();
            clip_text(&mut s, 2000);
            a.result = s;
            a.ms = Some(a.started.elapsed().as_millis());
        }
    }

    pub(crate) fn next_eval_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Calls still running or waiting for the person to allow them.
    pub(crate) fn has_work(&self) -> bool {
        !self.pending.is_empty() || !self.confirm.is_empty()
    }
}

/// What a tool does now: answered, or an operation to poll.
pub(crate) enum Step {
    Done(ToolResult),
    Wait(Op, Duration),
}

impl From<ToolResult> for Step {
    fn from(r: ToolResult) -> Self {
        Step::Done(r)
    }
}

impl crate::app::Editor {
    /// The MCP server's frame: settings, listening, calls, pending work.
    pub fn mcp_tick(&mut self, ctx: &egui::Context) {
        let keep = crate::layout_store::enabled(&self.harness);
        self.mcp.init(keep);
        #[cfg(not(target_arch = "wasm32"))]
        self.mcp.sync_server(ctx);
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let info = self.mcp_session_json(0);
            self.mcp.sync_server_web(ctx, &info);
        }
        self.mcp.output.sync(&self.game.log, self.game.log_drained);
        let rev = (self.game.doc.id, self.game.doc.revision);
        if (self.mcp.doc_rev.0, self.mcp.doc_rev.1) != rev {
            self.mcp.doc_rev = (rev.0, rev.1, Instant::now());
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        self.mcp_publish_session();
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if let Some(w) = &mut self.mcp.web {
                for a in w.drain_auth_requests() {
                    self.mcp.auth_requests.push_back(a);
                }
            }
            while self
                .mcp
                .auth_requests
                .front()
                .is_some_and(|a| a.asked.elapsed() > CONFIRM_TIMEOUT)
            {
                if let Some(a) = self.mcp.auth_requests.pop_front() {
                    if let Some(w) = &self.mcp.web {
                        w.send_auth_decision(&a.auth_id, false);
                    }
                }
            }
        }
        let mut any_transport = false;
        #[cfg(not(target_arch = "wasm32"))]
        {
            any_transport |= self.mcp.server.is_some();
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            any_transport |= self.mcp.web.is_some();
        }
        if !any_transport {
            return;
        }
        let mut jobs: Vec<Job> = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(s) = &self.mcp.server {
            jobs.extend(s.jobs.try_iter());
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if let Some(w) = &mut self.mcp.web {
            jobs.extend(w.drain_jobs());
        }
        for job in jobs {
            let act = self.mcp.log_start(&job);
            match self.mcp_gate(&job) {
                Err(e) => self.mcp_finish(job.reply, act, ToolResult::error(e)),
                Ok(true) => {
                    ctx.request_repaint();
                    self.mcp.confirm.push_back((job, act, Instant::now()));
                }
                Ok(false) => self.mcp_run(job, act),
            }
        }
        // Calls the person didn't answer in time.
        while self.mcp.confirm.front().is_some_and(|(_, _, at)| at.elapsed() > CONFIRM_TIMEOUT) {
            let (job, act, _) = self.mcp.confirm.pop_front().unwrap();
            self.mcp_finish(job.reply, act, ToolResult::error("Nobody allowed this call in rustudio within 2 minutes (the MCP panel asks the person to allow writes)."));
        }
        let pending = std::mem::take(&mut self.mcp.pending);
        for mut p in pending {
            match self.mcp_poll(&mut p.op, ctx) {
                Some(r) => self.mcp_finish(p.reply, p.act, r),
                None if Instant::now() > p.deadline => {
                    let r = self.mcp_timeout(&p.op);
                    self.mcp_finish(p.reply, p.act, r);
                }
                None => self.mcp.pending.push(p),
            }
        }
        if !self.mcp.pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if !self.mcp.confirm.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        if !self.mcp.auth_requests.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(crate) fn mcp_finish(&mut self, reply: ReplySink, act: u64, r: ToolResult) {
        self.mcp.log_end(act, &r);
        self.mcp.deliver_reply(reply, r);
    }

    /// Runs a call (allowed, confirmed).
    pub(crate) fn mcp_run(&mut self, job: Job, act: u64) {
        let step = self.mcp_call(&job.tool, &job.args);
        match step {
            Step::Done(r) => self.mcp_finish(job.reply, act, r),
            Step::Wait(op, limit) => self.mcp.pending.push(Pending { reply: job.reply, act, op, deadline: Instant::now() + limit }),
        }
    }

    /// The person answered a confirmation.
    pub fn mcp_answer(&mut self, act: u64, allow: bool) {
        let Some(i) = self.mcp.confirm.iter().position(|(_, a, _)| *a == act) else { return };
        let (job, act, _) = self.mcp.confirm.remove(i).unwrap();
        if allow {
            self.mcp_run(job, act);
        } else {
            self.mcp_finish(job.reply, act, ToolResult::error("The person in rustudio declined this call."));
        }
    }

    fn mcp_is_live(&self) -> bool {
        self.live_team_create_ids().is_some() || self.mcp_live_activity().is_some_and(|l| l.joined)
    }

    /// Whether a call may run: Err(why not), Ok(needs the person's OK).
    fn mcp_gate(&self, job: &Job) -> Result<bool, String> {
        let def = tools::find(&job.tool).ok_or_else(|| format!("Unknown tool {}", job.tool))?;
        let s = &self.mcp.settings;
        let off = |g: Group| format!("The \"{}\" tool group is off in this rustudio window (top bar > MCP > Allowed tools).", g.label());
        if !s.groups.allows(def.group) {
            return Err(off(def.group));
        }
        let live = self.mcp_is_live();
        let target = job.args.get("target").and_then(|t| t.as_str()).unwrap_or("edit");
        // Luau on a Play side is Play's; in the edit DataModel it is an edit.
        let luau_play = def.name == "run_luau" && target != "edit";
        if luau_play && !s.groups.play {
            return Err(off(Group::Play));
        }
        let live_write = live && (def.doc_write || (def.name == "run_luau" && !luau_play) || def.name == "apply_project" || def.name == "ui_action" || def.name == "load_plugin" || def.name == "reload_plugin");
        if live_write && !s.groups.live {
            return Err(format!(
                "The open place is a live Team Create session: this call could change it for every collaborator, and \"{}\" is off (top bar > MCP > Allowed tools).",
                Group::Live.label()
            ));
        }
        let dry = def.name == "apply_project" && job.args.get("dry_run").and_then(|d| d.as_bool()).unwrap_or(true);
        let writes = def.write && !dry;
        let ask = !self.mcp.allow_all
            && match s.confirm {
                Confirm::Never => false,
                Confirm::Live => writes && (live_write || def.group == Group::Live),
                Confirm::Writes => writes,
            };
        Ok(ask)
    }

    /// Keeps this window's entry in the sessions folder current.
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    fn mcp_publish_session(&mut self) {
        let Some(port) = self.mcp.port() else { return };
        if self.mcp.session_t.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.mcp.session_t = Some(Instant::now());
        let info = self.mcp_session_json(port);
        if let Ok(mut s) = self.mcp.shared.lock() {
            s.info = info.clone();
        }
        let text = info.to_string();
        if text == self.mcp.session_json {
            return;
        }
        if let Some(dir) = sessions::dir() {
            let file = dir.join(format!("{}.json", std::process::id()));
            if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&file, &text).is_ok() {
                self.mcp.session_file = Some(file);
                self.mcp.session_json = text;
            }
        }
    }

    pub(crate) fn mcp_mode(&self) -> &'static str {
        use rustudio_engine::runtime::RunMode;
        match self.game.play.as_ref().map(|p| p.mode) {
            None => "edit",
            Some(RunMode::Run) => "run",
            Some(_) => "play",
        }
    }

    fn mcp_session_json(&self, port: u16) -> J {
        let doc = &self.game.doc;
        let live = self.live_team_create_ids();
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let url = format!("http://127.0.0.1:{port}/mcp");
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let url = {
            let _ = port;
            self.mcp.url().unwrap_or_default()
        };
        #[cfg(not(target_arch = "wasm32"))]
        let pid = std::process::id();
        #[cfg(target_arch = "wasm32")]
        let pid = 0u32;
        json!({
            "pid": pid,
            "port": port,
            "url": url,
            "title": doc.title,
            "file": doc.path.as_ref().map(|p| p.display().to_string()),
            "place_id": doc.cloud.as_ref().map(|o| o.place_id),
            "universe_id": doc.cloud.as_ref().map(|o| o.universe_id),
            "live": live.is_some(),
            "mode": self.mcp_mode(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: &str, text: &str) -> LogLine {
        LogLine { at: at.into(), level: Level::Info, text: text.into() }
    }

    #[test]
    fn clip_text_keeps_char_boundaries() {
        // Thai is three bytes: 2000 falls inside the 667th character.
        let mut thai = "ก".repeat(1000);
        clip_text(&mut thai, 2000);
        assert_eq!(thai.chars().count(), 667);
        assert!(thai.ends_with('…'));

        // Emoji are four bytes: 401 falls inside the 101st.
        let mut emoji = "😀".repeat(101);
        clip_text(&mut emoji, 401);
        assert_eq!(emoji.chars().count(), 101);
        assert!(emoji.ends_with('…'));

        // Fits: untouched, no ellipsis.
        let mut short = "สวัสดี".to_string();
        clip_text(&mut short, 300);
        assert_eq!(short, "สวัสดี");
    }

    #[test]
    fn output_mirror_follows_appends_trims_and_clears() {
        let mut m = OutputMirror::default();
        let mut log = vec![line("1", "a"), line("2", "b")];
        m.sync(&log, 0);
        assert_eq!(m.next, 2);
        log.push(line("3", "c"));
        m.sync(&log, 0);
        assert_eq!(m.since(2).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["c"]);
        // The panel trims its oldest lines: nothing is taken twice.
        log.drain(0..2);
        log.push(line("4", "d"));
        m.sync(&log, 2);
        assert_eq!(m.next, 4);
        // Cleared, then new lines.
        log.clear();
        log.push(line("5", "e"));
        m.sync(&log, 2);
        assert_eq!(m.since(4).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["e"]);
        // Cleared and refilled to the same length: still seen as new.
        log.clear();
        log.push(line("6", "f"));
        m.sync(&log, 2);
        assert_eq!(m.since(5).map(|l| l.text.as_str()).collect::<Vec<_>>(), ["f"]);
        // Nothing new: nothing added.
        m.sync(&log, 2);
        assert_eq!(m.next, 6);
    }
}
