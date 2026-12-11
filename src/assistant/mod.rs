//! Native Roblox Studio AI Assistant for Rustudio.
//!
//! Talks directly to Roblox's official Studio Assistant backend
//! (`apis.roblox.com/studio-assistant/v1/*`, `credit-metering-service`, and
//! `wss://realtime-signalr.roblox.com/userhub`) using the signed-in Roblox
//! session, and executes tool calls against Rustudio's live editor & Luau VM.

pub mod byok;
pub mod tools;
pub mod ui;

use std::collections::{HashMap, HashSet};
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

use rustudio_account::assistant::{
    self as api, ApiMessage, AssistantMode, ContentBlock, ConversationPayload,
    CreateConversationRequest, LlmConfig, QuotaSummary, SequenceBuffer, StreamEvent,
    SystemPromptRequest,
};
#[cfg(not(target_arch = "wasm32"))]
use rustudio_account::assistant::RealtimeConnection;
use rustudio_core::time::Instant;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as J};

use crate::account::client_snapshot;
use crate::app::Editor;
use crate::mcp::Op;

pub use byok::{AssistantProvider, ByokConfig, ModelOption};

const MAX_SAVED_THREADS: usize = 40;
const MAX_TRANSIENT_RETRIES: u8 = 2;
const MAX_TOOL_RESULT_CHARS: usize = 64_000;
const AUTO_RETRY_MAX_PARTIAL_TEXT: usize = 800;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnState {
    SignedOut,
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanItem {
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlanState {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub items: Vec<PlanItem>,
    pub finalized: bool,
}

#[derive(Clone, Debug)]
pub struct AskQuestionOption {
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct AskQuestion {
    pub question: String,
    pub options: Vec<AskQuestionOption>,
    pub answer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolCallStatus {
    AwaitingApproval,
    Running,
    Done,
    Error,
    Denied,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCallRecord {
    pub id: String,
    pub name: String,
    pub input: J,
    #[serde(default)]
    pub thought_signature: Option<String>,
    pub status: ToolCallStatus,
    #[serde(default)]
    pub output_preview: String,
    #[serde(default)]
    pub result_content: Vec<J>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(skip)]
    pub expanded: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThinkingBlock {
    pub thinking: String,
    #[serde(default)]
    pub signature: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    pub role: String, // "user" | "assistant"
    pub text: String,
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub thinking_signature: Option<String>,
    #[serde(default)]
    pub thinking_blocks: Vec<ThinkingBlock>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallRecord>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub context_note: Option<String>,
    #[serde(skip)]
    pub thinking_expanded: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadUsage {
    pub last_input_tokens: Option<u64>,
    pub last_output_tokens: Option<u64>,
    pub last_cache_read_tokens: Option<u64>,
    pub total_tokens: u64,
    pub last_usage_msg_count: usize,
}

#[derive(Clone, Debug)]
pub struct ContextSnapshot {
    pub used_tokens: u64,
    pub max_tokens: u64,
    pub fraction: f32,
    pub exact: bool,
    pub last_input: Option<u64>,
    pub last_output: Option<u64>,
    pub cache_read: Option<u64>,
    pub session_total: u64,
    pub system_and_tools_est: u64,
    pub conversation_est: u64,
    pub model_label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub mode: AssistantMode,
    #[serde(default)]
    pub agentic_mode: bool,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub plan: Option<PlanState>,
    #[serde(default)]
    pub usage: ThreadUsage,
}

impl Thread {
    pub fn new(mode: AssistantMode) -> Self {
        let now = now_ms();
        Self {
            id: format!("rs-thread-{now}"),
            title: "New chat".into(),
            created_ms: now,
            updated_ms: now,
            mode,
            agentic_mode: false,
            messages: Vec::new(),
            plan: None,
            usage: ThreadUsage::default(),
        }
    }

    /// Rough character-based token estimate (`chars / 4`) for messages in this thread.
    pub fn estimate_conversation_tokens(&self, from_msg_index: usize) -> u64 {
        let mut chars: usize = 0;
        for msg in self.messages.iter().skip(from_msg_index) {
            chars += msg.text.len() + msg.thinking.len() + 16;
            if let Some(ctx) = &msg.context_note {
                chars += ctx.len();
            }
            for tc in &msg.tool_calls {
                chars += tc.name.len() + tc.output_preview.len() + 32;
                chars += tc.input.to_string().len();
                for item in &tc.result_content {
                    if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                        chars += item
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map_or(0, str::len);
                    } else if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                        // Typical vision tile cost (~1,000 tokens ≈ 4,000 chars).
                        chars += 4_000;
                    }
                }
            }
        }
        (chars as u64 + 3) / 4
    }

    /// Converts the thread's UI messages into the wire `ApiMessage` history.
    ///
    /// When `include_latest_image` is `true` (BYOK multimodal providers like Anthropic/OpenAI/Gemini),
    /// the most recent screenshot `image` block is kept so the model directly sees the viewport,
    /// while older screenshots are stripped to keep payloads small.
    /// When `false` (Roblox's text-only default agent), all raw `image` blocks are stripped.
    pub fn to_api_messages(&self, include_latest_image: bool) -> Vec<ApiMessage> {
        // Locate the latest message+tool_call index that contains an image block.
        let latest_img_loc = if include_latest_image {
            let mut found = None;
            for (mi, msg) in self.messages.iter().enumerate() {
                for (ti, tc) in msg.tool_calls.iter().enumerate() {
                    if tc
                        .result_content
                        .iter()
                        .any(|b| b.get("type").and_then(|v| v.as_str()) == Some("image"))
                    {
                        found = Some((mi, ti));
                    }
                }
            }
            found
        } else {
            None
        };

        let mut out: Vec<ApiMessage> = Vec::new();
        for (mi, msg) in self.messages.iter().enumerate() {
            if msg.role == "user" {
                let mut text = msg.text.clone();
                if let Some(ctx) = &msg.context_note {
                    if !ctx.is_empty() {
                        text = format!("{ctx}\n\n{text}");
                    }
                }
                if !text.trim().is_empty() {
                    let block = ContentBlock::Text { text };
                    if out.last().is_some_and(|prev| prev.role == "user") {
                        out.last_mut().unwrap().content.push(block);
                    } else {
                        out.push(ApiMessage {
                            role: "user".into(),
                            content: vec![block],
                        });
                    }
                }
            } else if msg.role == "assistant" {
                let mut blocks = Vec::new();
                // Upstream Anthropic/Roblox rejects Thinking blocks with missing,
                // empty, or concatenated/tampered signatures. Emit per-block
                // thinking entries when tracked; fall back to legacy single-block
                // fields for older persisted threads.
                if !msg.thinking_blocks.is_empty() {
                    for tb in &msg.thinking_blocks {
                        if !tb.thinking.is_empty() {
                            if let Some(sig) = tb.signature.as_deref().filter(|s| !s.is_empty()) {
                                blocks.push(ContentBlock::Thinking {
                                    thinking: tb.thinking.clone(),
                                    signature: sig.to_string(),
                                });
                            }
                        }
                    }
                } else if !msg.thinking.is_empty() {
                    if let Some(sig) = msg.thinking_signature.as_deref().filter(|s| !s.is_empty()) {
                        blocks.push(ContentBlock::Thinking {
                            thinking: msg.thinking.clone(),
                            signature: sig.to_string(),
                        });
                    }
                }
                if !msg.text.trim().is_empty() {
                    blocks.push(ContentBlock::Text {
                        text: msg.text.clone(),
                    });
                }
                let mut completed_tools = Vec::new();
                for (ti, tc) in msg.tool_calls.iter().enumerate() {
                    // Never emit a dangling ToolUse without a matching ToolResult
                    // (e.g. from an interrupted or errored mid-stream turn), which
                    // causes upstream `api_status_error` / HTTP 400 on future turns.
                    if !matches!(
                        tc.status,
                        ToolCallStatus::Done | ToolCallStatus::Error | ToolCallStatus::Denied
                    ) {
                        continue;
                    }
                    let tool_input = if tc.input.is_object() {
                        tc.input.clone()
                    } else {
                        json!({})
                    };
                    blocks.push(ContentBlock::ToolUse {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        input: tool_input,
                        thought_signature: tc.thought_signature.clone(),
                    });
                    let keep_img = latest_img_loc == Some((mi, ti));
                    let mut content: Vec<J> = tc
                        .result_content
                        .iter()
                        .filter_map(|b| sanitize_tool_result_block(b, keep_img))
                        .collect();
                    if content.is_empty() {
                        let fallback = if tc.output_preview.trim().is_empty() {
                            "[Tool completed]".to_string()
                        } else {
                            tc.output_preview.clone()
                        };
                        content.push(json!({ "type": "text", "text": fallback }));
                    }
                    completed_tools.push(ContentBlock::ToolResult {
                        id: tc.id.clone(),
                        name: tc.name.clone(),
                        content,
                        is_error: Some(tc.is_error || tc.status == ToolCallStatus::Denied),
                    });
                }
                if !blocks.is_empty() {
                    if out.last().is_some_and(|prev| prev.role == "assistant") {
                        out.last_mut().unwrap().content.extend(blocks);
                    } else {
                        out.push(ApiMessage {
                            role: "assistant".into(),
                            content: blocks,
                        });
                    }
                }
                if !completed_tools.is_empty() {
                    if out.last().is_some_and(|prev| prev.role == "user") {
                        out.last_mut().unwrap().content.extend(completed_tools);
                    } else {
                        out.push(ApiMessage {
                            role: "user".into(),
                            content: completed_tools,
                        });
                    }
                }
            }
        }
        out
    }
}

#[derive(Serialize, Deserialize)]
struct SavedStore {
    version: u32,
    auto_approve: bool,
    active_thread: Option<String>,
    threads: Vec<Thread>,
}

enum WorkerCmd {
    FetchQuota,
    SendTurn {
        request_id: String,
        thread_id: String,
        message_id: String,
        mode: AssistantMode,
        first_message: bool,
        use_agentic_mode: bool,
        place_id: Option<u64>,
        universe_id: Option<u64>,
        messages: Vec<ApiMessage>,
        tools: Vec<api::ToolDefinition>,
    },
    CancelTurn {
        request_id: String,
    },
    SearchAsset {
        tool_call_id: String,
        query: String,
        asset_type: String,
        limit: u32,
    },
    DownloadAsset {
        tool_call_id: String,
        asset_id: u64,
        asset_name: Option<String>,
        asset_type: Option<String>,
        parent_path: Option<String>,
    },
    AnalyzeScreenshot {
        tool_call_id: String,
        mime_type: String,
        data_b64: String,
        dimensions: String,
        user_question: String,
    },
    Shutdown,
}

enum WorkerEvt {
    ConnState(ConnState),
    Quota(QuotaSummary),
    Stream {
        request_id: String,
        event: StreamEvent,
    },
    TurnSendError {
        request_id: String,
        message: String,
    },
    AssetSearchDone {
        tool_call_id: String,
        result: Result<String, String>,
    },
    AssetDownloadDone {
        tool_call_id: String,
        asset_id: u64,
        asset_name: Option<String>,
        asset_type: Option<String>,
        parent_path: Option<String>,
        result: Result<Vec<u8>, String>,
    },
    VisionAnalysisDone {
        tool_call_id: String,
        dimensions: String,
        result: Result<String, String>,
    },
}

struct WorkerHandle {
    account_id: u64,
    tx: Sender<WorkerCmd>,
    rx: Receiver<WorkerEvt>,
}

/// Active streaming state for one in-flight assistant turn.
struct ActiveStream {
    request_id: String,
    thread_id: String,
    msg_index: usize,
    first_message: bool,
    retry_attempt: u8,
    cur_block_kind: HashMap<usize, String>,
    cur_thinking_idx: HashMap<usize, usize>,
    cur_tool_idx: HashMap<usize, usize>,
    cur_tool_json: HashMap<usize, String>,
    stop_reason: Option<String>,
    turn_input_tokens: Option<u64>,
    turn_output_tokens: Option<u64>,
    turn_cache_read_tokens: Option<u64>,
    last_event: Instant,
}

/// Scheduled automatic retry after a transient upstream error (e.g. `api_status_error`).
pub(crate) struct PendingRetry {
    pub thread_id: String,
    pub first_message: bool,
    pub attempt: u8,
    pub fire_at: Instant,
    pub reason: String,
}

/// In-flight async editor operation triggered by a tool call.
struct ActiveToolOp {
    thread_id: String,
    msg_index: usize,
    tool_index: usize,
    tool_call_id: String,
    kind: ActiveToolKind,
}

enum ActiveToolKind {
    Mcp {
        op: Op,
        deadline: Instant,
        is_screenshot: bool,
    },
    BgWait {
        deadline: Instant,
    },
    Questions {
        questions: Vec<AskQuestion>,
    },
}

type ModelsFetchMsg = (AssistantProvider, String, Result<Vec<ModelOption>, String>);

/// Editor-owned state for the native Roblox + BYOK AI Assistant panel.
pub struct Assistant {
    loaded: bool,
    pub threads: Vec<Thread>,
    pub active_thread_id: String,
    pub mode: AssistantMode,
    pub auto_approve: bool,
    pub byok: ByokConfig,
    pub settings_open: bool,
    pub models: HashMap<AssistantProvider, Vec<ModelOption>>,
    pub models_loading: HashSet<AssistantProvider>,
    pub models_error: HashMap<AssistantProvider, String>,
    pub model_filter: String,
    models_fingerprint: HashMap<AssistantProvider, String>,
    models_dirty_since: Option<Instant>,
    models_tx: Option<Sender<ModelsFetchMsg>>,
    models_rx: Option<Receiver<ModelsFetchMsg>>,
    pub input: String,
    pub conn_state: ConnState,
    pub quota: Option<QuotaSummary>,
    pub last_error: Option<String>,
    pub scroll_to_bottom: bool,
    pub plan_expanded: bool,
    pub expanded_activity_groups: HashSet<String>,
    egui_ctx: Option<egui::Context>,
    worker: Option<WorkerHandle>,
    byok_rx: Option<Receiver<WorkerEvt>>,
    byok_cancel: Option<Arc<AtomicBool>>,
    stream: Option<ActiveStream>,
    active_tool: Option<ActiveToolOp>,
    pending_turn_after_tools: Option<(String, usize)>,
    pub(crate) pending_retry: Option<PendingRetry>,
    last_quota_fetch: Option<Instant>,
}

impl Default for Assistant {
    fn default() -> Self {
        let initial = Thread::new(AssistantMode::Agent);
        let id = initial.id.clone();
        Self {
            loaded: false,
            threads: vec![initial],
            active_thread_id: id,
            mode: AssistantMode::Agent,
            auto_approve: false,
            byok: ByokConfig::default(),
            settings_open: false,
            models: HashMap::new(),
            models_loading: HashSet::new(),
            models_error: HashMap::new(),
            model_filter: String::new(),
            models_fingerprint: HashMap::new(),
            models_dirty_since: None,
            models_tx: None,
            models_rx: None,
            input: String::new(),
            conn_state: ConnState::SignedOut,
            quota: None,
            last_error: None,
            scroll_to_bottom: false,
            plan_expanded: true,
            expanded_activity_groups: HashSet::new(),
            egui_ctx: None,
            worker: None,
            byok_rx: None,
            byok_cancel: None,
            stream: None,
            active_tool: None,
            pending_turn_after_tools: None,
            pending_retry: None,
            last_quota_fetch: None,
        }
    }
}

impl Assistant {
    pub fn is_busy(&self) -> bool {
        self.stream.is_some()
            || self.active_tool.is_some()
            || self.pending_retry.is_some()
            || self.pending_turn_after_tools.is_some()
    }

    pub fn active_thread(&self) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == self.active_thread_id)
    }

    pub fn active_thread_mut(&mut self) -> Option<&mut Thread> {
        let id = self.active_thread_id.clone();
        self.threads.iter_mut().find(|t| t.id == id)
    }

    pub fn new_thread(&mut self) {
        self.cancel_active();
        let t = Thread::new(self.mode);
        self.active_thread_id = t.id.clone();
        self.threads.insert(0, t);
        if self.threads.len() > MAX_SAVED_THREADS {
            self.threads.truncate(MAX_SAVED_THREADS);
        }
        self.last_error = None;
        self.save_store();
    }

    pub fn select_thread(&mut self, id: &str) {
        if self.active_thread_id == id {
            return;
        }
        self.cancel_active();
        if let Some(t) = self.threads.iter().find(|t| t.id == id) {
            self.active_thread_id = t.id.clone();
            self.mode = t.mode;
            self.last_error = None;
            self.scroll_to_bottom = true;
        }
    }

    pub fn delete_active_thread(&mut self) {
        let id = self.active_thread_id.clone();
        self.delete_thread(&id);
    }

    pub fn refresh_quota(&mut self) {
        if self
            .last_quota_fetch
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
        {
            return;
        }
        if let Some(w) = &self.worker {
            self.last_quota_fetch = Some(Instant::now());
            let _ = w.tx.send(WorkerCmd::FetchQuota);
        }
    }

    pub fn mark_byok_keys_changed(&mut self) {
        self.byok.save();
        self.models_dirty_since = Some(Instant::now());
    }

    pub fn refresh_all_configured_models(&mut self, force: bool) {
        for prov in [
            AssistantProvider::Anthropic,
            AssistantProvider::OpenAI,
            AssistantProvider::Gemini,
        ] {
            self.refresh_provider_models(prov, force);
        }
    }

    pub fn refresh_provider_models(&mut self, provider: AssistantProvider, force: bool) {
        if !provider.is_byok() {
            return;
        }
        if !self.byok.has_credentials_for(provider) {
            self.models.remove(&provider);
            self.models_error.remove(&provider);
            self.models_loading.remove(&provider);
            self.models_fingerprint.remove(&provider);
            return;
        }
        let fp = self.byok.credential_fingerprint(provider);
        if !force
            && self.models_fingerprint.get(&provider).map(String::as_str) == Some(fp.as_str())
        {
            return;
        }
        if self.models_tx.is_none() {
            let (tx, rx) = mpsc::channel::<ModelsFetchMsg>();
            self.models_tx = Some(tx);
            self.models_rx = Some(rx);
        }
        let Some(tx) = self.models_tx.clone() else {
            return;
        };
        self.models_fingerprint.insert(provider, fp.clone());
        self.models_loading.insert(provider);
        self.models_error.remove(&provider);

        let cfg = self.byok.clone();
        let ctx_opt = self.egui_ctx.clone();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = std::thread::Builder::new()
                .name(format!("rustudio-models-{}", provider.label()))
                .spawn(move || {
                    let res = byok::fetch_models_native(&cfg, provider);
                    let _ = tx.send((provider, fp, res));
                    if let Some(c) = &ctx_opt {
                        c.request_repaint();
                    }
                });
        }
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(async move {
                let res = byok::fetch_models_web(&cfg, provider).await;
                let _ = tx.send((provider, fp, res));
                if let Some(c) = &ctx_opt {
                    c.request_repaint();
                }
            });
        }
    }

    fn poll_model_fetches(&mut self, panel_open: bool) {
        if let Some(rx) = &self.models_rx {
            let msgs: Vec<ModelsFetchMsg> = rx.try_iter().collect();
            for (prov, fp, res) in msgs {
                // Ignore stale responses if the key changed while in flight.
                if self.byok.credential_fingerprint(prov) != fp {
                    continue;
                }
                self.models_loading.remove(&prov);
                match res {
                    Ok(list) => {
                        self.models_error.remove(&prov);
                        if self.byok.model_for(prov).is_empty() {
                            if let Some(first) = list.first() {
                                self.byok.set_model_for(prov, first.id.clone());
                                self.byok.save();
                            }
                        }
                        self.models.insert(prov, list);
                    }
                    Err(e) => {
                        self.models.remove(&prov);
                        self.models_error.insert(prov, e);
                    }
                }
            }
        }

        if let Some(since) = self.models_dirty_since {
            if since.elapsed() >= Duration::from_millis(550) {
                self.models_dirty_since = None;
                self.refresh_all_configured_models(false);
            }
        } else if panel_open {
            // Auto-fetch once on open for any provider whose credentials haven't been queried yet.
            self.refresh_all_configured_models(false);
        }
    }

    pub fn delete_thread(&mut self, id: &str) {
        if self.active_thread_id == id {
            self.cancel_active();
        }
        self.threads.retain(|t| t.id != id);
        if self.threads.is_empty() {
            let t = Thread::new(self.mode);
            self.active_thread_id = t.id.clone();
            self.threads.push(t);
        } else if self.active_thread_id == id {
            self.active_thread_id = self.threads[0].id.clone();
            self.mode = self.threads[0].mode;
        }
        self.last_error = None;
        self.save_store();
    }

    pub fn cancel_active(&mut self) {
        if let Some(flag) = self.byok_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.byok_rx = None;
        self.pending_retry = None;
        let cancelled_stream = self.stream.take();
        if let Some(st) = &cancelled_stream {
            if let Some(w) = &self.worker {
                let _ = w.tx.send(WorkerCmd::CancelTurn {
                    request_id: st.request_id.clone(),
                });
            }
        }
        self.active_tool = None;
        self.pending_turn_after_tools = None;
        // If we cancelled mid-stream, drop half-streamed tool calls on the active
        // assistant message rather than marking incomplete tool JSON as Denied.
        if let Some(st) = cancelled_stream {
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == st.thread_id) {
                cleanup_failed_assistant_turn(t, st.msg_index);
            }
        }
        if let Some(thread) = self.active_thread_mut() {
            for msg in &mut thread.messages {
                for tc in &mut msg.tool_calls {
                    if matches!(tc.status, ToolCallStatus::AwaitingApproval | ToolCallStatus::Running) {
                        tc.status = ToolCallStatus::Denied;
                        tc.output_preview = "Cancelled by user.".into();
                        tc.is_error = true;
                    }
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn store_path() -> Option<PathBuf> {
        dirs::data_local_dir().map(|d| d.join("rustudio").join("assistant_threads.json"))
    }

    fn load_store(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.byok = ByokConfig::load();
        let raw_opt: Option<String> = {
            #[cfg(not(target_arch = "wasm32"))]
            {
                Self::store_path().and_then(|p| std::fs::read_to_string(p).ok())
            }
            #[cfg(target_arch = "wasm32")]
            {
                rustudio_account::store::load_str("rustudio_assistant_threads_v1")
            }
        };
        let Some(raw) = raw_opt else { return };
        let Ok(mut store) = serde_json::from_str::<SavedStore>(&raw) else { return };
        if store.threads.is_empty() {
            return;
        }
        // Clean up any unfinished tool states from a prior crash/close.
        for t in &mut store.threads {
            for m in &mut t.messages {
                for tc in &mut m.tool_calls {
                    if matches!(tc.status, ToolCallStatus::AwaitingApproval | ToolCallStatus::Running) {
                        tc.status = ToolCallStatus::Denied;
                        if tc.output_preview.is_empty() {
                            tc.output_preview = "Interrupted before completion.".into();
                        }
                    }
                }
            }
        }
        self.auto_approve = store.auto_approve;
        self.threads = store.threads;
        if let Some(active) = store.active_thread {
            if self.threads.iter().any(|t| t.id == active) {
                self.active_thread_id = active;
            } else {
                self.active_thread_id = self.threads[0].id.clone();
            }
        } else {
            self.active_thread_id = self.threads[0].id.clone();
        }
        if let Some(t) = self.active_thread() {
            self.mode = t.mode;
        }
    }

    fn save_store(&self) {
        // Strip raw base64 image payloads before persisting to disk / localStorage.
        let mut threads: Vec<Thread> = self
            .threads
            .iter()
            .take(MAX_SAVED_THREADS)
            .cloned()
            .collect();
        for t in &mut threads {
            for m in &mut t.messages {
                for tc in &mut m.tool_calls {
                    tc.result_content
                        .retain(|b| b.get("type").and_then(|v| v.as_str()) != Some("image"));
                }
            }
        }
        let store = SavedStore {
            version: 1,
            auto_approve: self.auto_approve,
            active_thread: Some(self.active_thread_id.clone()),
            threads,
        };
        let Ok(text) = serde_json::to_string_pretty(&store) else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = Self::store_path() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, text);
        }
        #[cfg(target_arch = "wasm32")]
        {
            rustudio_account::store::save_str("rustudio_assistant_threads_v1", &text);
        }
    }
}

impl Editor {
    /// Opens the AI Assistant panel and optionally pre-fills & sends a prompt.
    pub fn open_assistant_with_prompt(&mut self, prompt: Option<String>) {
        self.ui.panel_requests.push((crate::app::Tab::Assistant, Some(true)));
        if let Some(p) = prompt {
            if !p.trim().is_empty() {
                self.assistant_send_user_message(p);
            }
        }
    }

    /// Computes live context window occupancy for the active thread and model.
    pub fn assistant_context_snapshot(&self) -> ContextSnapshot {
        let prov = self.assistant.byok.provider;
        let active_model = self.assistant.byok.active_model();
        let model_label = if prov.is_byok() {
            if active_model.is_empty() {
                prov.label().to_string()
            } else {
                active_model.to_string()
            }
        } else {
            "Roblox Assistant".to_string()
        };

        let discovered_window = if prov.is_byok() && !active_model.is_empty() {
            self.assistant
                .models
                .get(&prov)
                .and_then(|list| list.iter().find(|m| m.id == active_model))
                .and_then(|m| m.context_window)
        } else {
            None
        };
        let max_tokens =
            discovered_window.unwrap_or_else(|| byok::known_context_window(prov, active_model));

        let base_overhead: u64 = if prov.is_byok() {
            if self.assistant.mode == AssistantMode::Plan {
                2_200
            } else {
                5_200
            }
        } else {
            3_000
        };
        let draft_est = (self.assistant.input.len() as u64 + 3) / 4;

        let Some(thread) = self.assistant.active_thread() else {
            return ContextSnapshot {
                used_tokens: draft_est,
                max_tokens,
                fraction: (draft_est as f32 / max_tokens.max(1) as f32).clamp(0.0, 1.0),
                exact: false,
                last_input: None,
                last_output: None,
                cache_read: None,
                session_total: 0,
                system_and_tools_est: 0,
                conversation_est: draft_est,
                model_label,
            };
        };

        let (used_tokens, exact, system_and_tools_est, conversation_est) =
            if let Some(last_in) = thread.usage.last_input_tokens {
                let last_out = thread.usage.last_output_tokens.unwrap_or(0);
                let delta_msgs = if thread.messages.len() > thread.usage.last_usage_msg_count {
                    thread.estimate_conversation_tokens(thread.usage.last_usage_msg_count)
                } else {
                    0
                };
                let used = last_in.saturating_add(last_out).saturating_add(delta_msgs).saturating_add(draft_est);
                let sys = base_overhead.min(used);
                (used, true, sys, used.saturating_sub(sys))
            } else {
                let conv = thread.estimate_conversation_tokens(0).saturating_add(draft_est);
                if thread.messages.is_empty() && draft_est == 0 {
                    (0, false, 0, 0)
                } else {
                    (base_overhead.saturating_add(conv), false, base_overhead, conv)
                }
            };

        ContextSnapshot {
            used_tokens,
            max_tokens,
            fraction: (used_tokens as f32 / max_tokens.max(1) as f32).clamp(0.0, 1.0),
            exact,
            last_input: thread.usage.last_input_tokens,
            last_output: thread.usage.last_output_tokens,
            cache_read: thread.usage.last_cache_read_tokens,
            session_total: thread.usage.total_tokens,
            system_and_tools_est,
            conversation_est,
            model_label,
        }
    }

    /// Frame tick: syncs Roblox account session with the Assistant worker,
    /// drains streamed events (Roblox + BYOK), and steps pending tool executions.
    pub fn assistant_tick(&mut self, ctx: &egui::Context) {
        self.assistant.load_store();
        self.assistant.egui_ctx = Some(ctx.clone());

        let panel_open = self.ui.panels_open.contains("AI Assistant")
            || self.mobile_ui.open_drawer == Some(crate::mobile_ui::MobileDrawer::Assistant);
        let signed_in_id = self.game.account.active_id();

        // Sync Roblox worker lifecycle with signed-in account.
        match (signed_in_id, self.assistant.worker.as_ref().map(|w| w.account_id)) {
            (None, Some(_)) => {
                if let Some(w) = self.assistant.worker.take() {
                    let _ = w.tx.send(WorkerCmd::Shutdown);
                }
                if !self.assistant.byok.provider.is_byok() {
                    self.assistant.cancel_active();
                }
                self.assistant.conn_state = ConnState::SignedOut;
                self.assistant.quota = None;
            }
            (None, None) => {
                self.assistant.conn_state = ConnState::SignedOut;
            }
            (Some(uid), Some(wid)) if uid != wid => {
                if let Some(w) = self.assistant.worker.take() {
                    let _ = w.tx.send(WorkerCmd::Shutdown);
                }
                if !self.assistant.byok.provider.is_byok() {
                    self.assistant.cancel_active();
                }
                self.assistant.quota = None;
                self.assistant_start_worker(uid, ctx.clone());
            }
            (Some(uid), None) if panel_open || self.assistant.is_busy() => {
                self.assistant_start_worker(uid, ctx.clone());
            }
            _ => {}
        }

        // Refresh Roblox quota periodically while the panel is open.
        if panel_open && self.assistant.worker.is_some() {
            let due = self
                .assistant
                .last_quota_fetch
                .map(|t| t.elapsed() >= Duration::from_secs(120))
                .unwrap_or(true);
            if due {
                self.assistant.last_quota_fetch = Some(Instant::now());
                if let Some(w) = &self.assistant.worker {
                    let _ = w.tx.send(WorkerCmd::FetchQuota);
                }
            }
        }

        // Poll dynamic BYOK `/models` discovery.
        self.assistant.poll_model_fetches(panel_open);

        // Drain Roblox worker events.
        let events: Vec<WorkerEvt> = self
            .assistant
            .worker
            .as_ref()
            .map(|w| w.rx.try_iter().collect())
            .unwrap_or_default();
        for evt in events {
            self.assistant_handle_worker_evt(evt);
        }

        // Drain BYOK streaming events.
        let byok_events: Vec<WorkerEvt> = self
            .assistant
            .byok_rx
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for evt in byok_events {
            self.assistant_handle_worker_evt(evt);
        }

        // Detect stalled stream (no frames for 120s).
        if self
            .assistant
            .stream
            .as_ref()
            .is_some_and(|s| s.last_event.elapsed() > Duration::from_secs(120))
        {
            self.assistant.cancel_active();
            self.assistant.last_error =
                Some("Timed out waiting for Assistant response.".into());
        }

        // Fire any scheduled transient-error retry once its backoff elapses.
        if self
            .assistant
            .pending_retry
            .as_ref()
            .is_some_and(|r| Instant::now() >= r.fire_at)
        {
            if let Some(retry) = self.assistant.pending_retry.take() {
                if self.assistant.active_thread_id == retry.thread_id
                    && self.assistant.stream.is_none()
                    && self.assistant.active_tool.is_none()
                {
                    self.assistant_dispatch_turn_with_retry(retry.first_message, retry.attempt);
                }
            }
        }

        // Poll any in-flight MCP / background tool operation.
        self.assistant_poll_active_tool(ctx);

        // Advance queued tool calls or fire follow-up conversation turn.
        self.assistant_advance_tool_queue();

        // Keep redrawing smoothly while streaming, running tools, or discovering models.
        if self.assistant.is_busy()
            || !self.assistant.models_loading.is_empty()
            || self.assistant.models_dirty_since.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(32));
        }
    }

    pub(crate) fn assistant_start_worker(&mut self, account_id: u64, ctx: egui::Context) {
        let Some(shared) = self.game.account.shared_client() else {
            self.assistant.conn_state = if self.game.account.checking() {
                ConnState::Connecting
            } else {
                ConnState::SignedOut
            };
            return;
        };
        let Ok(client) = client_snapshot(&shared) else {
            self.assistant.conn_state = ConnState::SignedOut;
            return;
        };
        let session = client.session;
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvt>();
        self.assistant.conn_state = ConnState::Connecting;
        self.assistant.worker = Some(WorkerHandle {
            account_id,
            tx: cmd_tx,
            rx: evt_rx,
        });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = std::thread::Builder::new()
                .name("rustudio-assistant".into())
                .spawn(move || run_worker(session, cmd_rx, evt_tx, ctx));
        }
        #[cfg(target_arch = "wasm32")]
        {
            wasm_bindgen_futures::spawn_local(run_web_worker(session, cmd_rx, evt_tx, ctx));
        }
    }

    /// Sends a new user prompt in the active thread.
    pub fn assistant_send_user_message(&mut self, raw_text: String) {
        let text = raw_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.assistant.byok.provider.is_byok() {
            let prov = self.assistant.byok.provider;
            if !self.assistant.byok.has_credentials_for(prov) {
                self.assistant.settings_open = true;
                self.assistant.last_error = Some(format!(
                    "Add your {} API key in API keys to send messages.",
                    prov.display_name()
                ));
                return;
            }
            if self.assistant.byok.active_model().is_empty() {
                self.assistant.refresh_all_configured_models(false);
                self.assistant.last_error = Some(
                    "Pick a model from the model selector (models may still be loading).".into(),
                );
                return;
            }
        } else if self.game.account.active_id().is_none() {
            self.assistant.last_error = Some(
                "Sign in to your Roblox account (or configure your own API key in the model menu) to use AI Assistant."
                    .into(),
            );
            return;
        }
        self.assistant.cancel_active();
        self.assistant.last_error = None;

        let context_note = tools::build_studio_context_reminder(self);
        let now = now_ms();
        let mode = self.assistant.mode;
        let is_first = self
            .assistant
            .active_thread()
            .map(|t| t.messages.is_empty())
            .unwrap_or(true);

        if let Some(thread) = self.assistant.active_thread_mut() {
            thread.mode = mode;
            thread.updated_ms = now;
            if thread.messages.is_empty() {
                thread.title = make_thread_title(&text);
                thread.agentic_mode = false;
            }
            thread.messages.push(ChatMessage {
                id: format!("u-{now}"),
                role: "user".into(),
                text,
                thinking: String::new(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: Vec::new(),
                model_name: None,
                context_note: Some(context_note),
                thinking_expanded: false,
            });
        }
        self.assistant.scroll_to_bottom = true;
        self.assistant.save_store();
        self.assistant_dispatch_turn(is_first);
    }

    /// Retries the latest failed or incomplete assistant turn in the active thread.
    pub fn assistant_retry_last_turn(&mut self) {
        if self.assistant.is_busy() {
            return;
        }
        self.assistant.last_error = None;
        self.assistant.pending_retry = None;

        let first_message = {
            let Some(thread) = self.assistant.active_thread_mut() else {
                return;
            };
            if thread.messages.is_empty() {
                return;
            }
            // If the last message is an incomplete/cut-off assistant reply with no
            // completed tool calls, replace it so the retry cleanly regenerates that turn.
            let drop_trailing_assistant = thread.messages.last().is_some_and(|m| {
                m.role == "assistant"
                    && !m.tool_calls.iter().any(|tc| {
                        matches!(
                            tc.status,
                            ToolCallStatus::Done | ToolCallStatus::Error | ToolCallStatus::Denied
                        )
                    })
            });
            if drop_trailing_assistant {
                thread.messages.pop();
            }
            if thread.messages.is_empty() {
                return;
            }
            !thread.messages.iter().any(|m| m.role == "assistant")
        };

        self.assistant.scroll_to_bottom = true;
        self.assistant.save_store();
        self.assistant_dispatch_turn_with_retry(first_message, 0);
    }

    fn assistant_dispatch_turn(&mut self, first_message: bool) {
        self.assistant_dispatch_turn_with_retry(first_message, 0);
    }

    fn assistant_dispatch_turn_with_retry(&mut self, first_message: bool, retry_attempt: u8) {
        let is_byok = self.assistant.byok.provider.is_byok();
        let now = now_ms();
        let request_id = format!("rs-req-{now}");
        let message_id = format!("rs-msg-{now}");
        let mode = self.assistant.mode;
        let has_roblox_session = self.game.account.active_id().is_some();

        if is_byok {
            let prov = self.assistant.byok.provider;
            if !self.assistant.byok.has_credentials_for(prov) {
                self.assistant.settings_open = true;
                self.assistant.last_error = Some(format!(
                    "Configure your {} API key first.",
                    prov.display_name()
                ));
                return;
            }
            if self.assistant.byok.active_model().is_empty() {
                self.assistant.refresh_all_configured_models(false);
                self.assistant.last_error = Some(
                    "Pick a model from the model selector (models may still be loading).".into(),
                );
                return;
            }
            let cfg = self.assistant.byok.clone();
            let tool_defs =
                tools::byok_tool_definitions(mode == AssistantMode::Plan, has_roblox_session);
            let system = byok::build_byok_system_prompt(mode == AssistantMode::Plan);

            let Some(thread) = self.assistant.active_thread_mut() else {
                return;
            };
            let thread_id = thread.id.clone();
            let api_messages = thread.to_api_messages(true);

            let msg_index = thread.messages.len();
            thread.messages.push(ChatMessage {
                id: message_id,
                role: "assistant".into(),
                text: String::new(),
                thinking: String::new(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: Vec::new(),
                model_name: Some(cfg.active_model().to_string()),
                context_note: None,
                thinking_expanded: false,
            });
            thread.updated_ms = now;

            let (tx, rx) = mpsc::channel::<WorkerEvt>();
            let cancel = Arc::new(AtomicBool::new(false));
            self.assistant.byok_rx = Some(rx);
            self.assistant.byok_cancel = Some(cancel.clone());
            self.assistant.stream = Some(ActiveStream {
                request_id: request_id.clone(),
                thread_id,
                msg_index,
                first_message,
                retry_attempt,
                cur_block_kind: HashMap::new(),
                cur_thinking_idx: HashMap::new(),
                cur_tool_idx: HashMap::new(),
                cur_tool_json: HashMap::new(),
                stop_reason: None,
                turn_input_tokens: None,
                turn_output_tokens: None,
                turn_cache_read_tokens: None,
                last_event: Instant::now(),
            });

            let ctx_opt = self.assistant.egui_ctx.clone();
            #[cfg(not(target_arch = "wasm32"))]
            {
                let _ = std::thread::Builder::new()
                    .name("rustudio-assistant-byok".into())
                    .spawn(move || {
                        let req_id_ev = request_id.clone();
                        let res = byok::stream_turn_native(
                            &cfg,
                            &system,
                            &api_messages,
                            &tool_defs,
                            &cancel,
                            |ev| {
                                let _ = tx.send(WorkerEvt::Stream {
                                    request_id: req_id_ev.clone(),
                                    event: ev,
                                });
                                if let Some(c) = &ctx_opt {
                                    c.request_repaint();
                                }
                            },
                        );
                        if let Err(err) = res {
                            let _ = tx.send(WorkerEvt::TurnSendError {
                                request_id,
                                message: err,
                            });
                            if let Some(c) = &ctx_opt {
                                c.request_repaint();
                            }
                        }
                    });
            }
            #[cfg(target_arch = "wasm32")]
            {
                wasm_bindgen_futures::spawn_local(async move {
                    let req_id_ev = request_id.clone();
                    let res = byok::stream_turn_web(
                        &cfg,
                        &system,
                        &api_messages,
                        &tool_defs,
                        &cancel,
                        |ev| {
                            let _ = tx.send(WorkerEvt::Stream {
                                request_id: req_id_ev.clone(),
                                event: ev,
                            });
                            if let Some(c) = &ctx_opt {
                                c.request_repaint();
                            }
                        },
                    )
                    .await;
                    if let Err(err) = res {
                        let _ = tx.send(WorkerEvt::TurnSendError {
                            request_id,
                            message: err,
                        });
                        if let Some(c) = &ctx_opt {
                            c.request_repaint();
                        }
                    }
                });
            }
            return;
        }

        let Some(worker_tx) = self.assistant.worker.as_ref().map(|w| w.tx.clone()) else {
            self.assistant.last_error =
                Some("Connecting to Roblox Assistant… please try again in a moment.".into());
            return;
        };
        let tool_defs = tools::tool_definitions(mode == AssistantMode::Plan);

        let place_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.place_id)
            .filter(|&id| id > 0);
        let universe_id = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| c.universe_id)
            .filter(|&id| id > 0);

        let Some(thread) = self.assistant.active_thread_mut() else {
            return;
        };
        let thread_id = thread.id.clone();
        let use_agentic_mode = if first_message { false } else { thread.agentic_mode };
        let api_messages = thread.to_api_messages(false);

        // Append empty assistant placeholder message to stream into.
        let msg_index = thread.messages.len();
        thread.messages.push(ChatMessage {
            id: message_id.clone(),
            role: "assistant".into(),
            text: String::new(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        thread.updated_ms = now;

        self.assistant.stream = Some(ActiveStream {
            request_id: request_id.clone(),
            thread_id: thread_id.clone(),
            msg_index,
            first_message,
            retry_attempt,
            cur_block_kind: HashMap::new(),
            cur_thinking_idx: HashMap::new(),
            cur_tool_idx: HashMap::new(),
            cur_tool_json: HashMap::new(),
            stop_reason: None,
            turn_input_tokens: None,
            turn_output_tokens: None,
            turn_cache_read_tokens: None,
            last_event: Instant::now(),
        });

        let _ = worker_tx.send(WorkerCmd::SendTurn {
            request_id,
            thread_id,
            message_id,
            mode,
            first_message,
            use_agentic_mode,
            place_id,
            universe_id,
            messages: api_messages,
            tools: tool_defs,
        });
    }

    fn assistant_handle_worker_evt(&mut self, evt: WorkerEvt) {
        match evt {
            WorkerEvt::ConnState(st) => {
                self.assistant.conn_state = st;
            }
            WorkerEvt::Quota(q) => {
                self.assistant.quota = Some(q);
            }
            WorkerEvt::TurnSendError { request_id, message } => {
                let stream_loc = self
                    .assistant
                    .stream
                    .as_ref()
                    .filter(|s| s.request_id == request_id)
                    .map(|s| (s.thread_id.clone(), s.msg_index));
                if let Some((thread_id, msg_index)) = stream_loc {
                    self.assistant.stream = None;
                    log::warn!(target: "rustudio::assistant", "Turn send error: {message}");
                    self.assistant.last_error = Some(message);
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        cleanup_failed_assistant_turn(t, msg_index);
                    }
                    self.assistant.save_store();
                }
            }
            WorkerEvt::Stream { request_id, event } => {
                self.assistant_apply_stream_event(&request_id, event);
            }
            WorkerEvt::AssetSearchDone { tool_call_id, result } => {
                if self
                    .assistant
                    .active_tool
                    .as_ref()
                    .is_some_and(|t| t.tool_call_id == tool_call_id)
                {
                    let op = self.assistant.active_tool.take().unwrap();
                    match result {
                        Ok(text) => self.assistant_complete_tool(
                            &op.thread_id,
                            op.msg_index,
                            op.tool_index,
                            vec![json!({ "type": "text", "text": text })],
                            false,
                        ),
                        Err(e) => self.assistant_complete_tool(
                            &op.thread_id,
                            op.msg_index,
                            op.tool_index,
                            vec![json!({ "type": "text", "text": e })],
                            true,
                        ),
                    }
                }
            }
            WorkerEvt::AssetDownloadDone {
                tool_call_id,
                asset_id,
                asset_name,
                asset_type,
                parent_path,
                result,
            } => {
                if self
                    .assistant
                    .active_tool
                    .as_ref()
                    .is_some_and(|t| t.tool_call_id == tool_call_id)
                {
                    let op = self.assistant.active_tool.take().unwrap();
                    let outcome = result.and_then(|bytes| {
                        tools::insert_downloaded_asset(
                            &mut self.game.doc,
                            asset_id,
                            &bytes,
                            asset_name.as_deref(),
                            asset_type.as_deref(),
                            parent_path.as_deref(),
                        )
                    });
                    match outcome {
                        Ok(msg) => self.assistant_complete_tool(
                            &op.thread_id,
                            op.msg_index,
                            op.tool_index,
                            vec![json!({ "type": "text", "text": msg })],
                            false,
                        ),
                        Err(e) => self.assistant_complete_tool(
                            &op.thread_id,
                            op.msg_index,
                            op.tool_index,
                            vec![json!({ "type": "text", "text": e })],
                            true,
                        ),
                    }
                }
            }
            WorkerEvt::VisionAnalysisDone {
                tool_call_id,
                dimensions,
                result,
            } => {
                if self
                    .assistant
                    .active_tool
                    .as_ref()
                    .is_some_and(|t| t.tool_call_id == tool_call_id)
                {
                    let op = self.assistant.active_tool.take().unwrap();
                    match result {
                        Ok(description) => {
                            let text = if dimensions.is_empty() {
                                description
                            } else {
                                format!("Viewport screenshot ({dimensions}):\n{description}")
                            };
                            self.assistant_complete_tool(
                                &op.thread_id,
                                op.msg_index,
                                op.tool_index,
                                vec![json!({ "type": "text", "text": text })],
                                false,
                            );
                        }
                        Err(e) => {
                            self.assistant_complete_tool(
                                &op.thread_id,
                                op.msg_index,
                                op.tool_index,
                                vec![json!({
                                    "type": "text",
                                    "text": format!("Captured viewport screenshot ({dimensions}), but visual analysis failed: {e}")
                                })],
                                true,
                            );
                        }
                    }
                }
            }
        }
    }

    fn assistant_apply_stream_event(&mut self, request_id: &str, event: StreamEvent) {
        let Some(stream) = self.assistant.stream.as_mut() else {
            return;
        };
        if stream.request_id != request_id {
            return;
        }
        stream.last_event = Instant::now();
        let thread_id = stream.thread_id.clone();
        let msg_index = stream.msg_index;
        let auto_approve = self.assistant.auto_approve;

        let mut finish_turn = false;
        let mut stream_err: Option<(String, String)> = None;

        match event {
            StreamEvent::MessageStart { metadata } => {
                if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                    if let Some(am) = metadata.agentic_mode {
                        t.agentic_mode = am;
                    }
                    if let Some(m) = t.messages.get_mut(msg_index) {
                        if metadata.model_name.is_some() {
                            m.model_name = metadata.model_name;
                        }
                    }
                }
            }
            StreamEvent::ContentStart {
                content_id,
                block_type,
                tool_id,
                tool_name,
                thought_signature,
            } => {
                stream.cur_block_kind.insert(content_id, block_type.clone());
                if block_type == "thinking" {
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        if let Some(m) = t.messages.get_mut(msg_index) {
                            let idx = m.thinking_blocks.len();
                            m.thinking_blocks.push(ThinkingBlock {
                                thinking: String::new(),
                                signature: None,
                            });
                            stream.cur_thinking_idx.insert(content_id, idx);
                            if idx > 0 && !m.thinking.is_empty() {
                                m.thinking.push_str("\n\n");
                            }
                            if m.thinking_blocks.len() > 1 {
                                m.thinking_signature = None;
                            }
                        }
                    }
                } else if block_type == "tool_use" {
                    let name = tool_name.unwrap_or_default();
                    let needs_ok = !auto_approve && tools::is_mutating_tool(&name);
                    let status = if needs_ok {
                        ToolCallStatus::AwaitingApproval
                    } else {
                        ToolCallStatus::Running
                    };
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        if let Some(m) = t.messages.get_mut(msg_index) {
                            let idx = m.tool_calls.len();
                            m.tool_calls.push(ToolCallRecord {
                                id: tool_id.unwrap_or_else(|| format!("call-{content_id}")),
                                name,
                                input: json!({}),
                                thought_signature,
                                status,
                                output_preview: String::new(),
                                result_content: Vec::new(),
                                is_error: false,
                                expanded: false,
                            });
                            stream.cur_tool_idx.insert(content_id, idx);
                            stream.cur_tool_json.insert(content_id, String::new());
                        }
                    }
                }
            }
            StreamEvent::TextDelta { text, .. } => {
                if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                    if let Some(m) = t.messages.get_mut(msg_index) {
                        m.text.push_str(&text);
                    }
                }
            }
            StreamEvent::ThinkingDelta {
                content_id,
                thinking,
                signature,
            } => {
                if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                    if let Some(m) = t.messages.get_mut(msg_index) {
                        let tb_idx = *stream.cur_thinking_idx.entry(content_id).or_insert_with(|| {
                            let idx = m.thinking_blocks.len();
                            if idx > 0 && !m.thinking.is_empty() {
                                m.thinking.push_str("\n\n");
                            }
                            m.thinking_blocks.push(ThinkingBlock {
                                thinking: String::new(),
                                signature: None,
                            });
                            idx
                        });
                        if let Some(tb) = m.thinking_blocks.get_mut(tb_idx) {
                            tb.thinking.push_str(&thinking);
                            if let Some(sig) = signature.as_deref() {
                                tb.signature.get_or_insert_with(String::new).push_str(sig);
                            }
                        }
                        m.thinking.push_str(&thinking);
                        if m.thinking_blocks.len() == 1 {
                            if let Some(sig) = signature {
                                let s = m.thinking_signature.get_or_insert_with(String::new);
                                s.push_str(&sig);
                            }
                        } else {
                            m.thinking_signature = None;
                        }
                    }
                }
            }
            StreamEvent::JsonDelta {
                content_id,
                json_delta,
            } => {
                if let Some(buf) = stream.cur_tool_json.get_mut(&content_id) {
                    buf.push_str(&json_delta);
                }
            }
            StreamEvent::ContentEnd { content_id } => {
                if let (Some(&tc_idx), Some(raw_json)) = (
                    stream.cur_tool_idx.get(&content_id),
                    stream.cur_tool_json.remove(&content_id),
                ) {
                    let parsed = if raw_json.trim().is_empty() {
                        json!({})
                    } else {
                        match serde_json::from_str::<J>(&raw_json) {
                            Ok(v) if v.is_object() => v,
                            _ => json!({ "_raw": raw_json }),
                        }
                    };
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        if let Some(m) = t.messages.get_mut(msg_index) {
                            if let Some(tc) = m.tool_calls.get_mut(tc_idx) {
                                tc.input = parsed;
                            }
                        }
                    }
                }
            }
            StreamEvent::MessageDelta { stop_reason } => {
                if stop_reason.is_some() {
                    stream.stop_reason = stop_reason;
                }
            }
            StreamEvent::Usage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
            } => {
                if input_tokens.is_some() {
                    stream.turn_input_tokens = input_tokens;
                }
                if output_tokens.is_some() {
                    stream.turn_output_tokens = output_tokens;
                }
                if cache_read_tokens.is_some() {
                    stream.turn_cache_read_tokens = cache_read_tokens;
                }
                if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                    if let Some(v) = input_tokens {
                        t.usage.last_input_tokens = Some(v);
                        t.usage.last_usage_msg_count = t.messages.len();
                    }
                    if let Some(v) = output_tokens {
                        t.usage.last_output_tokens = Some(v);
                        t.usage.last_usage_msg_count = t.messages.len();
                    }
                    if let Some(v) = cache_read_tokens {
                        t.usage.last_cache_read_tokens = Some(v);
                    }
                }
            }
            StreamEvent::MessageStop => {
                finish_turn = true;
            }
            StreamEvent::Error { code, message } => {
                stream_err = Some((code, message));
                finish_turn = true;
            }
            StreamEvent::Unknown(_) => {}
        }

        if finish_turn {
            let finished = self.assistant.stream.take();
            let stop_reason = finished.as_ref().and_then(|s| s.stop_reason.clone());
            let retry_attempt = finished.as_ref().map_or(0, |s| s.retry_attempt);
            let first_message = finished.as_ref().is_some_and(|s| s.first_message);
            if let Some(st) = &finished {
                let turn_sum = st.turn_input_tokens.unwrap_or(0) + st.turn_output_tokens.unwrap_or(0);
                if turn_sum > 0 {
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        t.usage.total_tokens = t.usage.total_tokens.saturating_add(turn_sum);
                        if let Some(v) = st.turn_input_tokens {
                            t.usage.last_input_tokens = Some(v);
                        }
                        if let Some(v) = st.turn_output_tokens {
                            t.usage.last_output_tokens = Some(v);
                        }
                        if let Some(v) = st.turn_cache_read_tokens {
                            t.usage.last_cache_read_tokens = Some(v);
                        }
                        t.usage.last_usage_msg_count = t.messages.len();
                    }
                }
            }
            if let Some((code, message)) = stream_err {
                log::warn!(
                    target: "rustudio::assistant",
                    "Assistant stream error (attempt {}/{}): code={code} message={message}",
                    retry_attempt + 1,
                    MAX_TRANSIENT_RETRIES + 1,
                );
                let (partial_text_len, has_executed_tools) = self
                    .assistant
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| t.messages.get(msg_index))
                    .map(|m| {
                        let executed = m.tool_calls.iter().any(|tc| {
                            matches!(
                                tc.status,
                                ToolCallStatus::Done | ToolCallStatus::Error | ToolCallStatus::Denied
                            )
                        });
                        (m.text.len(), executed)
                    })
                    .unwrap_or((0, false));

                let can_auto_retry = is_retryable_stream_error(&code, &message)
                    && retry_attempt < MAX_TRANSIENT_RETRIES
                    && !has_executed_tools
                    && partial_text_len < AUTO_RETRY_MAX_PARTIAL_TEXT
                    && self.assistant.active_thread_id == thread_id;

                if can_auto_retry {
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        if msg_index < t.messages.len() && t.messages[msg_index].role == "assistant" {
                            t.messages.remove(msg_index);
                        }
                    }
                    let delay = Duration::from_millis(1500 * u64::from(retry_attempt + 1));
                    self.assistant.pending_retry = Some(PendingRetry {
                        thread_id,
                        first_message,
                        attempt: retry_attempt + 1,
                        fire_at: Instant::now() + delay,
                        reason: code,
                    });
                } else {
                    let msg = if message.is_empty() || message == code {
                        if retry_attempt > 0 {
                            format!(
                                "Roblox Assistant hit an upstream error ({code}) after retrying. Click Retry or try again in a moment."
                            )
                        } else {
                            format!(
                                "Roblox Assistant error ({code}) — upstream error, try sending again."
                            )
                        }
                    } else {
                        format!("Roblox Assistant error ({code}): {message}")
                    };
                    self.assistant.last_error = Some(msg);
                    if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
                        cleanup_failed_assistant_turn(t, msg_index);
                    }
                }
            } else {
                let has_tools = self
                    .assistant
                    .threads
                    .iter()
                    .find(|t| t.id == thread_id)
                    .and_then(|t| t.messages.get(msg_index))
                    .is_some_and(|m| !m.tool_calls.is_empty());
                if stop_reason.as_deref() == Some("tool_use") || has_tools {
                    self.assistant.pending_turn_after_tools = Some((thread_id, msg_index));
                } else {
                    // Refresh quota after a completed response.
                    if let Some(w) = &self.assistant.worker {
                        let _ = w.tx.send(WorkerCmd::FetchQuota);
                    }
                }
            }
            self.assistant.save_store();
        }
    }

    fn assistant_poll_active_tool(&mut self, ctx: &egui::Context) {
        let Some(mut active) = self.assistant.active_tool.take() else {
            return;
        };
        match &mut active.kind {
            ActiveToolKind::Mcp {
                op,
                deadline,
                is_screenshot,
            } => {
                let shot = *is_screenshot;
                if let Some(res) = self.mcp_poll(op, ctx) {
                    let (content, is_error) = tools::mcp_result_to_content(res, shot);
                    if shot && !is_error {
                        self.assistant_handle_screenshot_result(active, content);
                    } else {
                        self.assistant_complete_tool(
                            &active.thread_id,
                            active.msg_index,
                            active.tool_index,
                            content,
                            is_error,
                        );
                    }
                } else if Instant::now() > *deadline {
                    let res = self.mcp_timeout(op);
                    let (content, is_error) = tools::mcp_result_to_content(res, shot);
                    self.assistant_complete_tool(
                        &active.thread_id,
                        active.msg_index,
                        active.tool_index,
                        content,
                        is_error,
                    );
                } else {
                    self.assistant.active_tool = Some(active);
                }
            }
            ActiveToolKind::BgWait { deadline } => {
                if Instant::now() > *deadline {
                    self.assistant_complete_tool(
                        &active.thread_id,
                        active.msg_index,
                        active.tool_index,
                        vec![json!({ "type": "text", "text": "Timed out waiting for Roblox web request." })],
                        true,
                    );
                } else {
                    self.assistant.active_tool = Some(active);
                }
            }
            ActiveToolKind::Questions { .. } => {
                // Handled interactively by the UI (`assistant_submit_questions`).
                self.assistant.active_tool = Some(active);
            }
        }
    }

    fn assistant_advance_tool_queue(&mut self) {
        if self.assistant.stream.is_some() || self.assistant.active_tool.is_some() {
            return;
        }
        let Some((thread_id, msg_index)) = self.assistant.pending_turn_after_tools.clone() else {
            return;
        };

        // Find the next tool call in this message that hasn't finished yet.
        let next = self
            .assistant
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .and_then(|t| t.messages.get(msg_index))
            .and_then(|m| {
                m.tool_calls
                    .iter()
                    .enumerate()
                    .find(|(_, tc)| {
                        matches!(
                            tc.status,
                            ToolCallStatus::AwaitingApproval | ToolCallStatus::Running
                        )
                    })
                    .map(|(i, tc)| (i, tc.id.clone(), tc.name.clone(), tc.input.clone(), tc.status.clone()))
            });

        match next {
            Some((_, _, _, _, ToolCallStatus::AwaitingApproval)) => {
                // Wait for the user to click Allow or Deny in the UI.
            }
            Some((tool_idx, tool_id, tool_name, tool_input, ToolCallStatus::Running)) => {
                self.assistant_run_one_tool(&thread_id, msg_index, tool_idx, &tool_id, &tool_name, &tool_input);
            }
            None => {
                // Every tool call in this turn has completed! Send results back to the LLM.
                self.assistant.pending_turn_after_tools = None;
                if self.assistant.active_thread_id == thread_id {
                    self.assistant_dispatch_turn(false);
                }
            }
            _ => {}
        }
    }

    fn assistant_run_one_tool(
        &mut self,
        thread_id: &str,
        msg_index: usize,
        tool_index: usize,
        tool_call_id: &str,
        name: &str,
        input: &J,
    ) {
        match tools::execute_tool(self, name, input) {
            tools::ToolExec::Done { content, is_error } => {
                if (name == "screen_capture" || name == "screenshot") && !is_error {
                    let active = ActiveToolOp {
                        thread_id: thread_id.to_string(),
                        msg_index,
                        tool_index,
                        tool_call_id: tool_call_id.to_string(),
                        kind: ActiveToolKind::BgWait {
                            deadline: Instant::now() + Duration::from_secs(35),
                        },
                    };
                    self.assistant_handle_screenshot_result(active, content);
                } else {
                    self.assistant_complete_tool(thread_id, msg_index, tool_index, content, is_error);
                }
            }
            tools::ToolExec::McpOp {
                op,
                timeout_secs,
                is_screenshot,
            } => {
                self.assistant.active_tool = Some(ActiveToolOp {
                    thread_id: thread_id.to_string(),
                    msg_index,
                    tool_index,
                    tool_call_id: tool_call_id.to_string(),
                    kind: ActiveToolKind::Mcp {
                        op,
                        deadline: Instant::now() + Duration::from_secs(timeout_secs),
                        is_screenshot,
                    },
                });
            }
            tools::ToolExec::BgSearchAsset {
                query,
                asset_type,
                limit,
            } => {
                if let Some(w) = &self.assistant.worker {
                    let _ = w.tx.send(WorkerCmd::SearchAsset {
                        tool_call_id: tool_call_id.to_string(),
                        query,
                        asset_type,
                        limit,
                    });
                    self.assistant.active_tool = Some(ActiveToolOp {
                        thread_id: thread_id.to_string(),
                        msg_index,
                        tool_index,
                        tool_call_id: tool_call_id.to_string(),
                        kind: ActiveToolKind::BgWait {
                            deadline: Instant::now() + Duration::from_secs(25),
                        },
                    });
                } else {
                    self.assistant_complete_tool(
                        thread_id,
                        msg_index,
                        tool_index,
                        vec![json!({ "type": "text", "text": "Not signed in to Roblox." })],
                        true,
                    );
                }
            }
            tools::ToolExec::BgInsertAsset {
                asset_id,
                asset_name,
                asset_type,
                parent_path,
            } => {
                if let Some(w) = &self.assistant.worker {
                    let _ = w.tx.send(WorkerCmd::DownloadAsset {
                        tool_call_id: tool_call_id.to_string(),
                        asset_id,
                        asset_name,
                        asset_type,
                        parent_path,
                    });
                    self.assistant.active_tool = Some(ActiveToolOp {
                        thread_id: thread_id.to_string(),
                        msg_index,
                        tool_index,
                        tool_call_id: tool_call_id.to_string(),
                        kind: ActiveToolKind::BgWait {
                            deadline: Instant::now() + Duration::from_secs(45),
                        },
                    });
                } else {
                    self.assistant_complete_tool(
                        thread_id,
                        msg_index,
                        tool_index,
                        vec![json!({ "type": "text", "text": "Not signed in to Roblox." })],
                        true,
                    );
                }
            }
            tools::ToolExec::AwaitUserQuestions { questions } => {
                self.assistant.active_tool = Some(ActiveToolOp {
                    thread_id: thread_id.to_string(),
                    msg_index,
                    tool_index,
                    tool_call_id: tool_call_id.to_string(),
                    kind: ActiveToolKind::Questions { questions },
                });
            }
        }
    }

    fn assistant_handle_screenshot_result(&mut self, active: ActiveToolOp, content: Vec<J>) {
        let mut img_data: Option<(String, String)> = None;
        let mut dimensions = String::new();
        for blk in &content {
            match blk.get("type").and_then(|v| v.as_str()) {
                Some("image") => {
                    if let Some(data) = blk.get("data").and_then(|v| v.as_str()) {
                        let mime = blk
                            .get("mimeType")
                            .and_then(|v| v.as_str())
                            .unwrap_or("image/png")
                            .to_string();
                        img_data = Some((mime, data.to_string()));
                    }
                }
                Some("text") => {
                    if let Some(t) = blk.get("text").and_then(|v| v.as_str()) {
                        if dimensions.is_empty() {
                            dimensions = t.to_string();
                        }
                    }
                }
                _ => {}
            }
        }

        let Some((mime_type, data_b64)) = img_data else {
            self.assistant_complete_tool(
                &active.thread_id,
                active.msg_index,
                active.tool_index,
                content,
                false,
            );
            return;
        };

        // BYOK providers (Anthropic / OpenAI / Gemini) support vision natively — compress to
        // compact JPEG and hand the image straight to the active model without a Roblox round-trip.
        if self.assistant.byok.provider.is_byok() {
            let (send_mime, send_b64) =
                transcode_screenshot_to_jpeg(&data_b64).unwrap_or((mime_type, data_b64));
            let note = if dimensions.is_empty() {
                "Captured viewport screenshot.".to_string()
            } else {
                format!("Captured viewport screenshot ({dimensions}).")
            };
            self.assistant_complete_tool(
                &active.thread_id,
                active.msg_index,
                active.tool_index,
                vec![
                    json!({ "type": "image", "mimeType": send_mime, "data": send_b64 }),
                    json!({ "type": "text", "text": note }),
                ],
                false,
            );
            return;
        }

        // Gather any explicit `question` arg on the screen_capture tool call + the latest user prompt
        // so the vision subagent directly answers what the user/assistant is checking.
        let mut focus_parts: Vec<String> = Vec::new();
        if let Some(t) = self.assistant.threads.iter().find(|t| t.id == active.thread_id) {
            if let Some(q) = t
                .messages
                .get(active.msg_index)
                .and_then(|m| m.tool_calls.get(active.tool_index))
                .and_then(|tc| tc.input.get("question"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                focus_parts.push(format!("Tool focus: {q}"));
            }
            if let Some(last_user) = t
                .messages
                .iter()
                .rev()
                .find(|m| m.role == "user" && !m.text.trim().is_empty())
            {
                let snippet: String = last_user.text.trim().chars().take(400).collect();
                focus_parts.push(format!("User's latest request: {snippet}"));
            }
        }
        let user_question = focus_parts.join("\n");

        if let Some(w) = &self.assistant.worker {
            let _ = w.tx.send(WorkerCmd::AnalyzeScreenshot {
                tool_call_id: active.tool_call_id.clone(),
                mime_type,
                data_b64,
                dimensions,
                user_question,
            });
            self.assistant.active_tool = Some(ActiveToolOp {
                thread_id: active.thread_id,
                msg_index: active.msg_index,
                tool_index: active.tool_index,
                tool_call_id: active.tool_call_id,
                kind: ActiveToolKind::BgWait {
                    deadline: Instant::now() + Duration::from_secs(35),
                },
            });
        } else {
            self.assistant_complete_tool(
                &active.thread_id,
                active.msg_index,
                active.tool_index,
                vec![json!({
                    "type": "text",
                    "text": "Captured viewport screenshot, but not signed in to Roblox to run visual analysis."
                })],
                true,
            );
        }
    }

    fn assistant_complete_tool(
        &mut self,
        thread_id: &str,
        msg_index: usize,
        tool_index: usize,
        content: Vec<J>,
        is_error: bool,
    ) {
        let preview = summarize_tool_content(&content);
        if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
            if let Some(m) = t.messages.get_mut(msg_index) {
                if let Some(tc) = m.tool_calls.get_mut(tool_index) {
                    tc.status = if is_error {
                        ToolCallStatus::Error
                    } else {
                        ToolCallStatus::Done
                    };
                    tc.is_error = is_error;
                    tc.output_preview = preview;
                    tc.result_content = content;
                }
            }
        }
        self.assistant.save_store();
    }

    /// User clicked Allow / Deny / Always Allow on a pending tool call card.
    pub fn assistant_decide_tool(&mut self, msg_index: usize, tool_index: usize, allow: bool, always: bool) {
        if always {
            self.assistant.auto_approve = true;
        }
        let thread_id = self.assistant.active_thread_id.clone();
        if let Some(t) = self.assistant.threads.iter_mut().find(|t| t.id == thread_id) {
            if let Some(m) = t.messages.get_mut(msg_index) {
                if let Some(tc) = m.tool_calls.get_mut(tool_index) {
                    if allow {
                        tc.status = ToolCallStatus::Running;
                    } else {
                        tc.status = ToolCallStatus::Denied;
                        tc.is_error = true;
                        tc.output_preview = "The user declined this tool call.".into();
                        tc.result_content = vec![json!({
                            "type": "text",
                            "text": "The tool call was declined by the user."
                        })];
                    }
                }
                if always {
                    for tc in &mut m.tool_calls {
                        if tc.status == ToolCallStatus::AwaitingApproval {
                            tc.status = ToolCallStatus::Running;
                        }
                    }
                }
            }
        }
        self.assistant.save_store();
    }

    /// User submitted answers for an interactive `ask_questions` card.
    pub fn assistant_submit_questions(&mut self) {
        let Some(active) = self.assistant.active_tool.take() else {
            return;
        };
        if let ActiveToolKind::Questions { questions } = active.kind {
            let formatted: Vec<J> = questions
                .iter()
                .map(|q| json!({ "question": q.question, "answer": q.answer }))
                .collect();
            let text = serde_json::to_string_pretty(&formatted).unwrap_or_default();
            self.assistant_complete_tool(
                &active.thread_id,
                active.msg_index,
                active.tool_index,
                vec![json!({ "type": "text", "text": text })],
                false,
            );
        }
    }
}

struct VisionSubagentStream {
    tool_call_id: String,
    dimensions: String,
    seq: SequenceBuffer,
    text: String,
}

/// Background worker owning the persistent Roblox SignalR connection and HTTP calls (native).
#[cfg(not(target_arch = "wasm32"))]
fn run_worker(
    session: rustudio_account::Session,
    cmd_rx: Receiver<WorkerCmd>,
    evt_tx: Sender<WorkerEvt>,
    ctx: egui::Context,
) {
    let mut rt: Option<RealtimeConnection> = None;
    let mut last_connect_attempt: Option<Instant> = None;
    let mut last_keepalive = Instant::now();
    let mut prompt_cache: HashMap<AssistantMode, String> = HashMap::new();
    let mut active_streams: HashMap<String, SequenceBuffer> = HashMap::new();
    let mut vision_streams: HashMap<String, VisionSubagentStream> = HashMap::new();

    let notify = |evt: WorkerEvt| {
        let _ = evt_tx.send(evt);
        ctx.request_repaint();
    };

    // Initial quota fetch (`product=2` = Studio Assistant)
    if let Ok(q) = api::fetch_quota_summary(&session, api::ASSISTANT_QUOTA_PRODUCT) {
        notify(WorkerEvt::Quota(q));
    }

    loop {
        // Ensure SignalR connection is up (with 5s reconnect backoff).
        if rt.is_none()
            && last_connect_attempt.map_or(true, |t| t.elapsed() >= Duration::from_secs(5))
        {
            last_connect_attempt = Some(Instant::now());
            notify(WorkerEvt::ConnState(ConnState::Connecting));
            match RealtimeConnection::connect(&session) {
                Ok(mut conn) => {
                    conn.set_read_timeout(Some(Duration::from_millis(80)));
                    // Wait briefly for the Subscribed lifecycle frame
                    let dl = Instant::now() + Duration::from_secs(3);
                    while !conn.is_subscribed() && Instant::now() < dl {
                        if conn.poll_assistant_events().is_err() {
                            break;
                        }
                    }
                    notify(WorkerEvt::ConnState(ConnState::Connected));
                    rt = Some(conn);
                    last_keepalive = Instant::now();
                }
                Err(e) => {
                    notify(WorkerEvt::ConnState(ConnState::Error(e.to_string())));
                }
            }
        }

        // Drain all queued commands.
        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(mut c) = rt.take() {
                        c.close();
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Ok(WorkerCmd::FetchQuota) => {
                    if let Ok(q) = api::fetch_quota_summary(&session, api::ASSISTANT_QUOTA_PRODUCT) {
                        notify(WorkerEvt::Quota(q));
                    }
                }
                Ok(WorkerCmd::CancelTurn { request_id }) => {
                    active_streams.remove(&request_id);
                }
                Ok(WorkerCmd::SendTurn {
                    request_id,
                    thread_id,
                    message_id,
                    mode,
                    first_message,
                    use_agentic_mode,
                    place_id,
                    universe_id,
                    messages,
                    tools: tool_defs,
                }) => {
                    // Make sure realtime is connected before posting the turn.
                    if rt.is_none() {
                        match RealtimeConnection::connect(&session) {
                            Ok(mut conn) => {
                                conn.set_read_timeout(Some(Duration::from_millis(80)));
                                let dl = Instant::now() + Duration::from_secs(3);
                                while !conn.is_subscribed() && Instant::now() < dl {
                                    if conn.poll_assistant_events().is_err() {
                                        break;
                                    }
                                }
                                notify(WorkerEvt::ConnState(ConnState::Connected));
                                rt = Some(conn);
                            }
                            Err(e) => {
                                notify(WorkerEvt::TurnSendError {
                                    request_id,
                                    message: format!("Could not connect to Roblox Realtime: {e}"),
                                });
                                continue;
                            }
                        }
                    }

                    // Fetch & cache Roblox's official system prompt for this mode.
                    let system = if let Some(cached) = prompt_cache.get(&mode) {
                        cached.clone()
                    } else {
                        let sp_req = SystemPromptRequest {
                            model: "auto".into(),
                            assistant_mode: mode.as_str().into(),
                            is_debug_mode: false,
                            tools: tool_defs.clone(),
                        };
                        match api::fetch_system_prompt(&session, &sp_req) {
                            Ok(p) => {
                                prompt_cache.insert(mode, p.clone());
                                p
                            }
                            Err(_) => String::new(),
                        }
                    };

                    active_streams.insert(request_id.clone(), SequenceBuffer::new());
                    let req = CreateConversationRequest {
                        thread_id,
                        message_id,
                        request_id: request_id.clone(),
                        conversation: ConversationPayload {
                            system,
                            llm_config: LlmConfig::default(),
                            messages,
                            tools: tool_defs,
                        },
                        first_message,
                        use_agentic_mode,
                        assistant_mode: mode.as_str().into(),
                        new_quota_checking: Some(true),
                        place_id,
                        universe_id,
                    };
                    if let Err(e) = api::send_conversation(&session, &req) {
                        active_streams.remove(&request_id);
                        notify(WorkerEvt::TurnSendError {
                            request_id,
                            message: e.to_string(),
                        });
                    }
                }
                Ok(WorkerCmd::SearchAsset {
                    tool_call_id,
                    query,
                    asset_type,
                    limit,
                }) => {
                    let result = tools::run_bg_asset_search(&session, &query, &asset_type, limit);
                    notify(WorkerEvt::AssetSearchDone {
                        tool_call_id,
                        result,
                    });
                }
                Ok(WorkerCmd::DownloadAsset {
                    tool_call_id,
                    asset_id,
                    asset_name,
                    asset_type,
                    parent_path,
                }) => {
                    let result = session
                        .download_asset(asset_id, None)
                        .map_err(|e| format!("Failed to download asset {asset_id}: {e}"));
                    notify(WorkerEvt::AssetDownloadDone {
                        tool_call_id,
                        asset_id,
                        asset_name,
                        asset_type,
                        parent_path,
                        result,
                    });
                }
                Ok(WorkerCmd::AnalyzeScreenshot {
                    tool_call_id,
                    mime_type,
                    data_b64,
                    dimensions,
                    user_question,
                }) => {
                    // Ensure realtime SignalR is connected so we receive the subagent stream.
                    if rt.is_none() {
                        match RealtimeConnection::connect(&session) {
                            Ok(mut conn) => {
                                conn.set_read_timeout(Some(Duration::from_millis(80)));
                                let dl = Instant::now() + Duration::from_secs(3);
                                while !conn.is_subscribed() && Instant::now() < dl {
                                    if conn.poll_assistant_events().is_err() {
                                        break;
                                    }
                                }
                                notify(WorkerEvt::ConnState(ConnState::Connected));
                                rt = Some(conn);
                            }
                            Err(e) => {
                                notify(WorkerEvt::VisionAnalysisDone {
                                    tool_call_id,
                                    dimensions,
                                    result: Err(format!("Could not connect to Roblox Realtime: {e}")),
                                });
                                continue;
                            }
                        }
                    }

                    // Compress large PNGs down to crisp <=1280px JPEG for fast upload & vision latency.
                    let (send_mime, send_b64) =
                        transcode_screenshot_to_jpeg(&data_b64).unwrap_or((mime_type, data_b64));

                    let ts = now_ms();
                    let req_id = format!("rs-vis-{ts}");
                    let mut user_prompt = String::from(
                        "Describe concisely and accurately what is shown in this Roblox Studio 3D viewport screenshot, including exact colors, materials, lighting, visible 3D objects, and any 2D UI. Only describe what is genuinely visible in the image.",
                    );
                    if !user_question.trim().is_empty() {
                        user_prompt.push_str("\n\n");
                        user_prompt.push_str(user_question.trim());
                    }

                    let build_req = |model: &str| CreateConversationRequest {
                        thread_id: format!("rs-vis-thread-{ts}"),
                        message_id: format!("rs-vis-msg-{ts}"),
                        request_id: req_id.clone(),
                        conversation: ConversationPayload {
                            system: "You are a specialized datamodel viewport Screen Capture and Analysis subagent for Roblox Studio Assistant.\n- Your job is to accurately describe what is shown in the captured viewport image and answer any visual questions about it.\n- Be concrete and precise about colors, shapes, positions, lighting, and UI.\n- Only talk about the datamodel viewport (3D content and 2D UIs); ignore anything outside it.\n- Never guess or invent details that are not clearly visible in the image.".into(),
                            llm_config: LlmConfig {
                                model: model.to_string(),
                                thinking_mode: None,
                                max_tokens: Some(1024),
                                ..Default::default()
                            },
                            messages: vec![ApiMessage {
                                role: "user".into(),
                                content: vec![
                                    ContentBlock::Image {
                                        mime_type: send_mime.clone(),
                                        data: send_b64.clone(),
                                    },
                                    ContentBlock::Text {
                                        text: user_prompt.clone(),
                                    },
                                ],
                            }],
                            tools: Vec::new(),
                        },
                        first_message: true,
                        use_agentic_mode: false,
                        assistant_mode: AssistantMode::Agent.as_str().into(),
                        new_quota_checking: Some(true),
                        place_id: None,
                        universe_id: None,
                    };

                    let send_res = api::send_subagent_conversation(
                        &session,
                        &build_req(api::VISION_SUBAGENT_MODEL),
                    )
                    .or_else(|_| {
                        api::send_subagent_conversation(
                            &session,
                            &build_req(api::VISION_SUBAGENT_FALLBACK_MODEL),
                        )
                    });

                    match send_res {
                        Ok(()) => {
                            vision_streams.insert(
                                req_id,
                                VisionSubagentStream {
                                    tool_call_id,
                                    dimensions,
                                    seq: SequenceBuffer::new(),
                                    text: String::new(),
                                },
                            );
                        }
                        Err(e) => {
                            notify(WorkerEvt::VisionAnalysisDone {
                                tool_call_id,
                                dimensions,
                                result: Err(e.to_string()),
                            });
                        }
                    }
                }
            }
        }

        // Poll SignalR stream frames.
        if let Some(conn) = rt.as_mut() {
            if last_keepalive.elapsed() >= Duration::from_secs(15) {
                last_keepalive = Instant::now();
                if conn.keepalive().is_err() {
                    rt = None;
                    notify(WorkerEvt::ConnState(ConnState::Disconnected));
                    continue;
                }
            }
            match conn.poll_assistant_events() {
                Ok(envelopes) => {
                    for env in envelopes {
                        let mut finished = false;
                        if let Some(buf) = active_streams.get_mut(&env.request_id) {
                            for ev in buf.push(env.sequence_number, env.event) {
                                if ev.is_terminal() {
                                    finished = true;
                                }
                                notify(WorkerEvt::Stream {
                                    request_id: env.request_id.clone(),
                                    event: ev,
                                });
                            }
                            if finished {
                                active_streams.remove(&env.request_id);
                            }
                        } else if let Some(vs) = vision_streams.get_mut(&env.request_id) {
                            let mut vision_done: Option<Result<String, String>> = None;
                            for ev in vs.seq.push(env.sequence_number, env.event) {
                                match ev {
                                    StreamEvent::TextDelta { text, .. } => vs.text.push_str(&text),
                                    StreamEvent::MessageStop => {
                                        let trimmed = vs.text.trim().to_string();
                                        vision_done = Some(if trimmed.is_empty() {
                                            Err("Vision subagent returned an empty description.".into())
                                        } else {
                                            Ok(trimmed)
                                        });
                                    }
                                    StreamEvent::Error { code, message } => {
                                        vision_done = Some(Err(format!("{code}: {message}")));
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(result) = vision_done {
                                if let Some(done_vs) = vision_streams.remove(&env.request_id) {
                                    notify(WorkerEvt::VisionAnalysisDone {
                                        tool_call_id: done_vs.tool_call_id,
                                        dimensions: done_vs.dimensions,
                                        result,
                                    });
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    rt = None;
                    notify(WorkerEvt::ConnState(ConnState::Disconnected));
                }
            }
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }

        // Poll gap recovery on any active streams.
        let mut finished_ids = Vec::new();
        for (req_id, buf) in &mut active_streams {
            for ev in buf.poll_gap_recovery() {
                if ev.is_terminal() {
                    finished_ids.push(req_id.clone());
                }
                notify(WorkerEvt::Stream {
                    request_id: req_id.clone(),
                    event: ev,
                });
            }
        }
        for id in finished_ids {
            active_streams.remove(&id);
        }

        let mut finished_vision_ids = Vec::new();
        for (req_id, vs) in &mut vision_streams {
            for ev in vs.seq.poll_gap_recovery() {
                match ev {
                    StreamEvent::TextDelta { text, .. } => vs.text.push_str(&text),
                    StreamEvent::MessageStop => {
                        let trimmed = vs.text.trim().to_string();
                        finished_vision_ids.push((
                            req_id.clone(),
                            if trimmed.is_empty() {
                                Err("Vision subagent returned an empty description.".into())
                            } else {
                                Ok(trimmed)
                            },
                        ));
                    }
                    StreamEvent::Error { code, message } => {
                        finished_vision_ids.push((req_id.clone(), Err(format!("{code}: {message}"))));
                    }
                    _ => {}
                }
            }
        }
        for (req_id, result) in finished_vision_ids {
            if let Some(done_vs) = vision_streams.remove(&req_id) {
                notify(WorkerEvt::VisionAnalysisDone {
                    tool_call_id: done_vs.tool_call_id,
                    dimensions: done_vs.dimensions,
                    result,
                });
            }
        }
    }
}

/// Browser (`wasm32`) async worker owning the Roblox SignalR WebSocket (via `/__rbx_ws/` relay)
/// and async `/__rbx/` HTTP calls.
#[cfg(target_arch = "wasm32")]
async fn run_web_worker(
    session: rustudio_account::Session,
    cmd_rx: Receiver<WorkerCmd>,
    evt_tx: Sender<WorkerEvt>,
    ctx: egui::Context,
) {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::JsCast as _;

    let notify = |evt: WorkerEvt| {
        let _ = evt_tx.send(evt);
        ctx.request_repaint();
    };

    enum WsMsg {
        Ready,
        Text(String),
        Closed,
    }

    struct WebRt {
        ws: web_sys::WebSocket,
        rx: Rc<RefCell<VecDeque<WsMsg>>>,
        ready: bool,
        subscribed: bool,
        _onopen: Closure<dyn FnMut()>,
        _onmessage: Closure<dyn FnMut(web_sys::MessageEvent)>,
        _onclose: Closure<dyn FnMut(web_sys::CloseEvent)>,
        _onerror: Closure<dyn FnMut(web_sys::ErrorEvent)>,
    }

    impl WebRt {
        fn send_text(&self, s: &str) -> bool {
            self.ws.ready_state() == web_sys::WebSocket::OPEN && self.ws.send_with_str(s).is_ok()
        }
        fn close(&self) {
            let _ = self.ws.close();
        }
    }

    async fn connect_web_rt(session: &rustudio_account::Session) -> Result<WebRt, String> {
        let path = api::negotiate_realtime_path_async(session)
            .await
            .unwrap_or_else(|_| "/userhub".into());
        let win = web_sys::window().ok_or("No browser window")?;
        let loc = win.location();
        let proto = loc.protocol().unwrap_or_else(|_| "https:".into());
        let host = loc.host().unwrap_or_default();
        let ws_scheme = if proto == "http:" { "ws" } else { "wss" };
        let url = format!("{ws_scheme}://{host}/__rbx_ws/realtime-signalr.roblox.com{path}");

        let ws = web_sys::WebSocket::new(&url)
            .map_err(|e| format!("WebSocket open failed: {e:?}"))?;
        let queue: Rc<RefCell<VecDeque<WsMsg>>> = Rc::new(RefCell::new(VecDeque::new()));

        let ws_open = ws.clone();
        let cookie = session.cookie_value();
        let onopen = Closure::wrap(Box::new(move || {
            let auth = json!({
                "__rsw_auth": true,
                "cookie": cookie,
                "userAgent": api::STUDIO_USER_AGENT,
            });
            let _ = ws_open.send_with_str(&auth.to_string());
        }) as Box<dyn FnMut()>);
        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

        let q_msg = queue.clone();
        let ws_msg = ws.clone();
        let onmessage = Closure::wrap(Box::new(move |ev: web_sys::MessageEvent| {
            if let Some(txt) = ev.data().as_string() {
                if txt == r#"{"__rsw_ready":true}"# {
                    let _ = ws_msg.send_with_str("{\"protocol\":\"json\",\"version\":1}\u{1e}");
                    q_msg.borrow_mut().push_back(WsMsg::Ready);
                } else {
                    q_msg.borrow_mut().push_back(WsMsg::Text(txt));
                }
            }
        }) as Box<dyn FnMut(web_sys::MessageEvent)>);
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let q_close = queue.clone();
        let onclose = Closure::wrap(Box::new(move |_ev: web_sys::CloseEvent| {
            q_close.borrow_mut().push_back(WsMsg::Closed);
        }) as Box<dyn FnMut(web_sys::CloseEvent)>);
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let q_err = queue.clone();
        let onerror = Closure::wrap(Box::new(move |_ev: web_sys::ErrorEvent| {
            q_err.borrow_mut().push_back(WsMsg::Closed);
        }) as Box<dyn FnMut(web_sys::ErrorEvent)>);
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let mut rt = WebRt {
            ws,
            rx: queue,
            ready: false,
            subscribed: false,
            _onopen: onopen,
            _onmessage: onmessage,
            _onclose: onclose,
            _onerror: onerror,
        };

        // Wait up to 8s for relay + SignalR subscription.
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            let mut closed = false;
            while let Some(m) = rt.rx.borrow_mut().pop_front() {
                match m {
                    WsMsg::Ready => rt.ready = true,
                    WsMsg::Text(s) => {
                        let b = api::parse_signalr_text_frame(&s);
                        if b.subscribed {
                            rt.subscribed = true;
                        }
                        if b.ping {
                            let _ = rt.send_text("{\"type\":6}\u{1e}");
                        }
                    }
                    WsMsg::Closed => closed = true,
                }
            }
            if closed {
                return Err("Realtime relay closed during connect".into());
            }
            if rt.subscribed || (rt.ready && Instant::now() + Duration::from_secs(4) > deadline) {
                return Ok(rt);
            }
            rustudio_account::web::web_http::sleep_ms(60).await;
        }
        if rt.ready {
            Ok(rt)
        } else {
            rt.close();
            Err("Timed out connecting to Roblox Realtime relay".into())
        }
    }

    let mut rt: Option<WebRt> = None;
    let mut last_connect_attempt: Option<Instant> = None;
    let mut last_keepalive = Instant::now();
    let mut prompt_cache: HashMap<AssistantMode, String> = HashMap::new();
    let mut active_streams: HashMap<String, SequenceBuffer> = HashMap::new();
    let mut vision_streams: HashMap<String, VisionSubagentStream> = HashMap::new();

    if let Ok(q) = api::fetch_quota_summary_async(&session, api::ASSISTANT_QUOTA_PRODUCT).await {
        notify(WorkerEvt::Quota(q));
    }

    loop {
        if rt.is_none()
            && last_connect_attempt.map_or(true, |t| t.elapsed() >= Duration::from_secs(5))
        {
            last_connect_attempt = Some(Instant::now());
            notify(WorkerEvt::ConnState(ConnState::Connecting));
            match connect_web_rt(&session).await {
                Ok(conn) => {
                    notify(WorkerEvt::ConnState(ConnState::Connected));
                    rt = Some(conn);
                    last_keepalive = Instant::now();
                }
                Err(e) => {
                    notify(WorkerEvt::ConnState(ConnState::Error(e)));
                }
            }
        }

        loop {
            match cmd_rx.try_recv() {
                Ok(WorkerCmd::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(conn) = rt.take() {
                        conn.close();
                    }
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Ok(WorkerCmd::FetchQuota) => {
                    if let Ok(q) =
                        api::fetch_quota_summary_async(&session, api::ASSISTANT_QUOTA_PRODUCT).await
                    {
                        notify(WorkerEvt::Quota(q));
                    }
                }
                Ok(WorkerCmd::CancelTurn { request_id }) => {
                    active_streams.remove(&request_id);
                }
                Ok(WorkerCmd::SendTurn {
                    request_id,
                    thread_id,
                    message_id,
                    mode,
                    first_message,
                    use_agentic_mode,
                    place_id,
                    universe_id,
                    messages,
                    tools: tool_defs,
                }) => {
                    if rt.is_none() {
                        match connect_web_rt(&session).await {
                            Ok(conn) => {
                                notify(WorkerEvt::ConnState(ConnState::Connected));
                                rt = Some(conn);
                                last_keepalive = Instant::now();
                            }
                            Err(e) => {
                                notify(WorkerEvt::TurnSendError {
                                    request_id,
                                    message: e,
                                });
                                continue;
                            }
                        }
                    }

                    let system = if let Some(cached) = prompt_cache.get(&mode) {
                        cached.clone()
                    } else {
                        let sp_req = SystemPromptRequest {
                            model: "auto".into(),
                            assistant_mode: mode.as_str().into(),
                            is_debug_mode: false,
                            tools: tool_defs.clone(),
                        };
                        match api::fetch_system_prompt_async(&session, &sp_req).await {
                            Ok(p) => {
                                prompt_cache.insert(mode, p.clone());
                                p
                            }
                            Err(_) => String::new(),
                        }
                    };

                    active_streams.insert(request_id.clone(), SequenceBuffer::new());
                    let req = CreateConversationRequest {
                        thread_id,
                        message_id,
                        request_id: request_id.clone(),
                        conversation: ConversationPayload {
                            system,
                            llm_config: LlmConfig::default(),
                            messages,
                            tools: tool_defs,
                        },
                        first_message,
                        use_agentic_mode,
                        assistant_mode: mode.as_str().into(),
                        new_quota_checking: Some(true),
                        place_id,
                        universe_id,
                    };
                    if let Err(e) = api::send_conversation_async(&session, &req).await {
                        active_streams.remove(&request_id);
                        notify(WorkerEvt::TurnSendError {
                            request_id,
                            message: e.to_string(),
                        });
                    }
                }
                Ok(WorkerCmd::SearchAsset {
                    tool_call_id,
                    query,
                    asset_type,
                    limit,
                }) => {
                    let result =
                        tools::run_bg_asset_search_async(&session, &query, &asset_type, limit).await;
                    notify(WorkerEvt::AssetSearchDone {
                        tool_call_id,
                        result,
                    });
                }
                Ok(WorkerCmd::DownloadAsset {
                    tool_call_id,
                    asset_id,
                    asset_name,
                    asset_type,
                    parent_path,
                }) => {
                    let result = session
                        .download_asset_async(asset_id, None)
                        .await
                        .map_err(|e| format!("Failed to download asset {asset_id}: {e}"));
                    notify(WorkerEvt::AssetDownloadDone {
                        tool_call_id,
                        asset_id,
                        asset_name,
                        asset_type,
                        parent_path,
                        result,
                    });
                }
                Ok(WorkerCmd::AnalyzeScreenshot {
                    tool_call_id,
                    mime_type,
                    data_b64,
                    dimensions,
                    user_question,
                }) => {
                    if rt.is_none() {
                        match connect_web_rt(&session).await {
                            Ok(conn) => {
                                notify(WorkerEvt::ConnState(ConnState::Connected));
                                rt = Some(conn);
                                last_keepalive = Instant::now();
                            }
                            Err(e) => {
                                notify(WorkerEvt::VisionAnalysisDone {
                                    tool_call_id,
                                    dimensions,
                                    result: Err(e),
                                });
                                continue;
                            }
                        }
                    }

                    let (send_mime, send_b64) =
                        transcode_screenshot_to_jpeg(&data_b64).unwrap_or((mime_type, data_b64));
                    let ts = now_ms();
                    let req_id = format!("rs-vis-{ts}");
                    let mut user_prompt = String::from(
                        "Describe concisely and accurately what is shown in this Roblox Studio 3D viewport screenshot, including exact colors, materials, lighting, visible 3D objects, and any 2D UI. Only describe what is genuinely visible in the image.",
                    );
                    if !user_question.trim().is_empty() {
                        user_prompt.push_str("\n\n");
                        user_prompt.push_str(user_question.trim());
                    }
                    let build_req = |model: &str| CreateConversationRequest {
                        thread_id: format!("rs-vis-thread-{ts}"),
                        message_id: format!("rs-vis-msg-{ts}"),
                        request_id: req_id.clone(),
                        conversation: ConversationPayload {
                            system: "You are a specialized datamodel viewport Screen Capture and Analysis subagent for Roblox Studio Assistant.\n- Your job is to accurately describe what is shown in the captured viewport image and answer any visual questions about it.\n- Be concrete and precise about colors, shapes, positions, lighting, and UI.\n- Only talk about the datamodel viewport (3D content and 2D UIs); ignore anything outside it.\n- Never guess or invent details that are not clearly visible in the image.".into(),
                            llm_config: LlmConfig {
                                model: model.to_string(),
                                thinking_mode: None,
                                max_tokens: Some(1024),
                                ..Default::default()
                            },
                            messages: vec![ApiMessage {
                                role: "user".into(),
                                content: vec![
                                    ContentBlock::Image {
                                        mime_type: send_mime.clone(),
                                        data: send_b64.clone(),
                                    },
                                    ContentBlock::Text {
                                        text: user_prompt.clone(),
                                    },
                                ],
                            }],
                            tools: Vec::new(),
                        },
                        first_message: true,
                        use_agentic_mode: false,
                        assistant_mode: AssistantMode::Agent.as_str().into(),
                        new_quota_checking: Some(true),
                        place_id: None,
                        universe_id: None,
                    };

                    let send_res = match api::send_subagent_conversation_async(
                        &session,
                        &build_req(api::VISION_SUBAGENT_MODEL),
                    )
                    .await
                    {
                        Ok(()) => Ok(()),
                        Err(_) => {
                            api::send_subagent_conversation_async(
                                &session,
                                &build_req(api::VISION_SUBAGENT_FALLBACK_MODEL),
                            )
                            .await
                        }
                    };
                    match send_res {
                        Ok(()) => {
                            vision_streams.insert(
                                req_id,
                                VisionSubagentStream {
                                    tool_call_id,
                                    dimensions,
                                    seq: SequenceBuffer::new(),
                                    text: String::new(),
                                },
                            );
                        }
                        Err(e) => {
                            notify(WorkerEvt::VisionAnalysisDone {
                                tool_call_id,
                                dimensions,
                                result: Err(e.to_string()),
                            });
                        }
                    }
                }
            }
        }

        if let Some(conn) = rt.as_mut() {
            if last_keepalive.elapsed() >= Duration::from_secs(15) {
                last_keepalive = Instant::now();
                if !conn.send_text("{\"type\":6}\u{1e}") {
                    conn.close();
                    rt = None;
                    notify(WorkerEvt::ConnState(ConnState::Disconnected));
                    continue;
                }
            }
            let drained: Vec<WsMsg> = conn.rx.borrow_mut().drain(..).collect();
            let mut disconnected = false;
            for msg in drained {
                match msg {
                    WsMsg::Ready => conn.ready = true,
                    WsMsg::Closed => disconnected = true,
                    WsMsg::Text(raw) => {
                        let batch = api::parse_signalr_text_frame(&raw);
                        if batch.subscribed {
                            conn.subscribed = true;
                        }
                        if batch.ping {
                            let _ = conn.send_text("{\"type\":6}\u{1e}");
                        }
                        for env in batch.envelopes {
                            let mut finished = false;
                            if let Some(buf) = active_streams.get_mut(&env.request_id) {
                                for ev in buf.push(env.sequence_number, env.event) {
                                    if ev.is_terminal() {
                                        finished = true;
                                    }
                                    notify(WorkerEvt::Stream {
                                        request_id: env.request_id.clone(),
                                        event: ev,
                                    });
                                }
                                if finished {
                                    active_streams.remove(&env.request_id);
                                }
                            } else if let Some(vs) = vision_streams.get_mut(&env.request_id) {
                                let mut vision_done: Option<Result<String, String>> = None;
                                for ev in vs.seq.push(env.sequence_number, env.event) {
                                    match ev {
                                        StreamEvent::TextDelta { text, .. } => {
                                            vs.text.push_str(&text)
                                        }
                                        StreamEvent::MessageStop => {
                                            let trimmed = vs.text.trim().to_string();
                                            vision_done = Some(if trimmed.is_empty() {
                                                Err("Vision subagent returned an empty description."
                                                    .into())
                                            } else {
                                                Ok(trimmed)
                                            });
                                        }
                                        StreamEvent::Error { code, message } => {
                                            vision_done = Some(Err(format!("{code}: {message}")));
                                        }
                                        _ => {}
                                    }
                                }
                                if let Some(result) = vision_done {
                                    if let Some(done_vs) = vision_streams.remove(&env.request_id) {
                                        notify(WorkerEvt::VisionAnalysisDone {
                                            tool_call_id: done_vs.tool_call_id,
                                            dimensions: done_vs.dimensions,
                                            result,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if disconnected {
                conn.close();
                rt = None;
                notify(WorkerEvt::ConnState(ConnState::Disconnected));
            }
        }

        // Poll gap recovery on active streams.
        let mut finished_ids = Vec::new();
        for (req_id, buf) in &mut active_streams {
            for ev in buf.poll_gap_recovery() {
                if ev.is_terminal() {
                    finished_ids.push(req_id.clone());
                }
                notify(WorkerEvt::Stream {
                    request_id: req_id.clone(),
                    event: ev,
                });
            }
        }
        for id in finished_ids {
            active_streams.remove(&id);
        }

        let mut finished_vision_ids = Vec::new();
        for (req_id, vs) in &mut vision_streams {
            for ev in vs.seq.poll_gap_recovery() {
                match ev {
                    StreamEvent::TextDelta { text, .. } => vs.text.push_str(&text),
                    StreamEvent::MessageStop => {
                        let trimmed = vs.text.trim().to_string();
                        finished_vision_ids.push((
                            req_id.clone(),
                            if trimmed.is_empty() {
                                Err("Vision subagent returned an empty description.".into())
                            } else {
                                Ok(trimmed)
                            },
                        ));
                    }
                    StreamEvent::Error { code, message } => {
                        finished_vision_ids.push((req_id.clone(), Err(format!("{code}: {message}"))));
                    }
                    _ => {}
                }
            }
        }
        for (req_id, result) in finished_vision_ids {
            if let Some(done_vs) = vision_streams.remove(&req_id) {
                notify(WorkerEvt::VisionAnalysisDone {
                    tool_call_id: done_vs.tool_call_id,
                    dimensions: done_vs.dimensions,
                    result,
                });
            }
        }

        rustudio_account::web::web_http::sleep_ms(40).await;
    }
}

/// Decodes a base64 PNG/image screenshot, downscales to at most 1280px wide, and
/// re-encodes as quality-85 JPEG base64 so vision subagent uploads stay tiny (~60–100 KB) and fast.
fn transcode_screenshot_to_jpeg(b64: &str) -> Option<(String, String)> {
    let raw = base64_decode(b64)?;
    let img = image::load_from_memory(&raw).ok()?;
    let (w, h) = (img.width(), img.height());
    let rgb = if w > 1280 {
        let new_h = ((h as f64 * 1280.0) / w as f64).round().max(1.0) as u32;
        img.resize_exact(1280, new_h, image::imageops::FilterType::Triangle)
            .to_rgb8()
    } else {
        img.to_rgb8()
    };
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
    enc.encode_image(&rgb).ok()?;
    Some(("image/jpeg".to_string(), base64_encode(&out)))
}

fn base64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18 & 63) as usize] as char);
        out.push(T[(n >> 12 & 63) as usize] as char);
        out.push(if c.len() > 1 { T[(n >> 6 & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in s.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn summarize_tool_content(content: &[J]) -> String {
    let mut parts = Vec::new();
    let mut has_image = false;
    for block in content {
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    if !t.trim().is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
            Some("image") => {
                has_image = true;
            }
            _ => {}
        }
    }
    if has_image && parts.is_empty() {
        parts.push("Captured viewport screenshot.".into());
    }
    let joined = parts.join("\n");
    if joined.len() > 2400 {
        let end = joined.floor_char_boundary(2400);
        format!("{}… ({} chars)", &joined[..end], joined.len())
    } else {
        joined
    }
}

fn make_thread_title(prompt: &str) -> String {
    let first_line = prompt.lines().next().unwrap_or(prompt).trim();
    let mut title: String = first_line.chars().take(42).collect();
    if first_line.chars().count() > 42 {
        title.push('…');
    }
    if title.is_empty() {
        "New chat".into()
    } else {
        title
    }
}

/// Sanitizes a single tool result block before sending it back to an LLM API:
/// strips raw `image` blocks unless `keep_img` is true, drops empty text blocks
/// (which upstream Anthropic/Roblox rejects with HTTP 400), drops unrecognized
/// block types, and truncates oversized text payloads safely on a UTF-8 boundary.
fn sanitize_tool_result_block(b: &J, keep_img: bool) -> Option<J> {
    match b.get("type").and_then(|v| v.as_str()) {
        Some("image") if keep_img => {
            let data = b.get("data").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
            let mime = b.get("mimeType").and_then(|v| v.as_str()).unwrap_or("image/png");
            Some(json!({ "type": "image", "mimeType": mime, "data": data }))
        }
        Some("text") => {
            let text = b.get("text").and_then(|v| v.as_str())?;
            if text.is_empty() {
                return None;
            }
            if text.len() > MAX_TOOL_RESULT_CHARS {
                let end = text.floor_char_boundary(MAX_TOOL_RESULT_CHARS);
                let omitted = text.len() - end;
                Some(json!({
                    "type": "text",
                    "text": format!("{}\n… [truncated {omitted} chars]", &text[..end])
                }))
            } else {
                Some(json!({ "type": "text", "text": text }))
            }
        }
        _ => None,
    }
}

/// Returns true when a stream error is likely a transient upstream failure
/// (e.g. Roblox's `api_status_error`, provider 5xx/529 overload) that is safe
/// to automatically retry after a brief backoff.
fn is_retryable_stream_error(code: &str, message: &str) -> bool {
    let code_lc = code.to_ascii_lowercase();
    let msg_lc = message.to_ascii_lowercase();

    // Never auto-retry auth, quota, billing, safety, or explicit client-side 400 errors.
    if msg_lc.contains("quota")
        || msg_lc.contains("credit")
        || msg_lc.contains("unauthorized")
        || msg_lc.contains("forbidden")
        || msg_lc.contains("api key")
        || msg_lc.contains("http 400")
        || msg_lc.contains("http 401")
        || msg_lc.contains("http 403")
        || msg_lc.contains("invalid_request")
        || msg_lc.contains("content policy")
        || msg_lc.contains("safety")
    {
        return false;
    }

    matches!(
        code_lc.as_str(),
        "api_status_error"
            | "overloaded_error"
            | "internal_error"
            | "server_error"
            | "api_error"
            | "rate_limit_error"
            | "unavailable"
    ) || msg_lc.contains("http 5")
        || msg_lc.contains("http 429")
        || msg_lc.contains("overloaded")
        || msg_lc.contains("temporarily unavailable")
}

/// Cleans up an assistant message whose stream aborted with an error: drops any
/// half-streamed, never-executed tool calls so they don't spin forever or
/// poison subsequent turns, and removes the message entirely if nothing remains.
fn cleanup_failed_assistant_turn(thread: &mut Thread, msg_index: usize) {
    let Some(msg) = thread.messages.get_mut(msg_index) else {
        return;
    };
    if msg.role != "assistant" {
        return;
    }
    msg.tool_calls.retain(|tc| {
        matches!(
            tc.status,
            ToolCallStatus::Done | ToolCallStatus::Error | ToolCallStatus::Denied
        )
    });
    if msg.text.is_empty() && msg.thinking.is_empty() && msg.tool_calls.is_empty() {
        thread.messages.remove(msg_index);
    }
}

fn now_ms() -> u64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now().max(0.0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_converts_assistant_tool_calls_to_api_messages() {
        let mut t = Thread::new(AssistantMode::Agent);
        t.messages.push(ChatMessage {
            id: "u1".into(),
            role: "user".into(),
            text: "Inspect Workspace".into(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: Some("<system-reminder>Edit</system-reminder>".into()),
            thinking_expanded: false,
        });
        t.messages.push(ChatMessage {
            id: "a1".into(),
            role: "assistant".into(),
            text: String::new(),
            thinking: "Checking workspace".into(),
            thinking_signature: Some("sig-1".into()),
            thinking_blocks: Vec::new(),
            tool_calls: vec![ToolCallRecord {
                id: "call_1".into(),
                name: "search_game_tree".into(),
                input: json!({ "path": "Workspace" }),
                thought_signature: Some("tsig-1".into()),
                status: ToolCallStatus::Done,
                output_preview: "[]".into(),
                result_content: vec![json!({ "type": "text", "text": "[]" })],
                is_error: false,
                expanded: false,
            }],
            model_name: Some("Assistant/test".into()),
            context_note: None,
            thinking_expanded: false,
        });

        let api_msgs = t.to_api_messages(false);
        assert_eq!(api_msgs.len(), 3);
        assert_eq!(api_msgs[0].role, "user");
        assert_eq!(api_msgs[1].role, "assistant");
        assert_eq!(api_msgs[1].content.len(), 2); // Thinking + ToolUse
        assert_eq!(api_msgs[2].role, "user");
        assert!(matches!(
            &api_msgs[2].content[0],
            ContentBlock::ToolResult { id, name, is_error: Some(false), .. }
            if id == "call_1" && name == "search_game_tree"
        ));
    }

    #[test]
    fn tool_definitions_hide_mutating_tools_in_plan_mode() {
        let agent = tools::tool_definitions(false);
        let plan = tools::tool_definitions(true);
        assert!(agent.iter().any(|t| t.name == "multi_edit"));
        assert!(agent.iter().any(|t| t.name == "execute_luau"));
        assert!(!plan.iter().any(|t| t.name == "multi_edit"));
        assert!(!plan.iter().any(|t| t.name == "execute_luau"));
        assert!(plan.iter().any(|t| t.name == "finalize_plan"));
    }

    #[test]
    fn to_api_messages_strips_raw_image_blocks_from_tool_results() {
        let mut t = Thread::new(AssistantMode::Agent);
        t.messages.push(ChatMessage {
            id: "a1".into(),
            role: "assistant".into(),
            text: String::new(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![ToolCallRecord {
                id: "call_img".into(),
                name: "screen_capture".into(),
                input: json!({}),
                thought_signature: None,
                status: ToolCallStatus::Done,
                output_preview: "Bright red baseplate".into(),
                result_content: vec![
                    json!({ "type": "image", "mimeType": "image/png", "data": "AAAA" }),
                    json!({ "type": "text", "text": "Viewport screenshot: bright red baseplate" }),
                ],
                is_error: false,
                expanded: false,
            }],
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        let msgs = t.to_api_messages(false);
        assert_eq!(msgs.len(), 2);
        match &msgs[1].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content.len(), 1);
                assert_eq!(content[0]["type"], "text");
                assert_eq!(content[0]["text"], "Viewport screenshot: bright red baseplate");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        // BYOK mode preserves the latest screenshot image block for native vision models.
        let byok_msgs = t.to_api_messages(true);
        match &byok_msgs[1].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content.len(), 2);
                assert_eq!(content[0]["type"], "image");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn transcode_screenshot_to_jpeg_roundtrips_valid_png() {
        let red_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAIAAAACACAIAAABMXPacAAABLUlEQVR4nO3TMREAMAwDsST8ObcwtLwIePjzvol0dD0F0HoAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAKM9QHP4QH/xCXf5QAAAABJRU5ErkJggg==";
        let (mime, jpg_b64) = transcode_screenshot_to_jpeg(red_png_b64).expect("transcode failed");
        assert_eq!(mime, "image/jpeg");
        let bytes = base64_decode(&jpg_b64).expect("decode failed");
        assert!(bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
    }

    #[test]
    fn failed_stream_cleanup_and_to_api_messages_never_poison_thread() {
        let mut t = Thread::new(AssistantMode::Agent);
        t.messages.push(ChatMessage {
            id: "u1".into(),
            role: "user".into(),
            text: "make me a sword".into(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        // Simulated mid-stream `api_status_error`: unsigned thinking + partial text
        // + half-streamed `ask_questions` still in `Running`.
        t.messages.push(ChatMessage {
            id: "a1".into(),
            role: "assistant".into(),
            text: "I want to make sure I fix the right thing.".into(),
            thinking: "partial thought without signature".into(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![ToolCallRecord {
                id: "call_q".into(),
                name: "ask_questions".into(),
                input: json!({}),
                thought_signature: None,
                status: ToolCallStatus::Running,
                output_preview: String::new(),
                result_content: Vec::new(),
                is_error: false,
                expanded: false,
            }],
            model_name: Some("Assistant/test".into()),
            context_note: None,
            thinking_expanded: false,
        });

        // Even before cleanup, to_api_messages must strip unsigned Thinking and
        // dangling Running ToolUse blocks so upstream API never gets HTTP 400.
        let before = t.to_api_messages(false);
        assert_eq!(before.len(), 2);
        assert_eq!(before[1].role, "assistant");
        assert_eq!(before[1].content.len(), 1);
        assert!(matches!(&before[1].content[0], ContentBlock::Text { .. }));

        // Cleanup removes the stuck spinning tool call while keeping streamed text.
        cleanup_failed_assistant_turn(&mut t, 1);
        assert_eq!(t.messages.len(), 2);
        assert!(t.messages[1].tool_calls.is_empty());

        // An assistant turn with ONLY a half-streamed tool call is popped completely,
        // and a follow-up user message merges cleanly rather than creating invalid history.
        t.messages.push(ChatMessage {
            id: "a2".into(),
            role: "assistant".into(),
            text: String::new(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![ToolCallRecord {
                id: "call_q2".into(),
                name: "ask_questions".into(),
                input: json!({}),
                thought_signature: None,
                status: ToolCallStatus::Running,
                output_preview: String::new(),
                result_content: Vec::new(),
                is_error: false,
                expanded: false,
            }],
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        cleanup_failed_assistant_turn(&mut t, 2);
        assert_eq!(t.messages.len(), 2);
    }

    #[test]
    fn to_api_messages_preserves_multi_thinking_blocks_and_sanitizes_payloads() {
        let mut t = Thread::new(AssistantMode::Agent);
        t.messages.push(ChatMessage {
            id: "u1".into(),
            role: "user".into(),
            text: "check torso weld".into(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        t.messages.push(ChatMessage {
            id: "a1".into(),
            role: "assistant".into(),
            text: "Checking torso".into(),
            thinking: "thought one\n\nthought two".into(),
            thinking_signature: None,
            thinking_blocks: vec![
                ThinkingBlock {
                    thinking: "thought one".into(),
                    signature: Some("sig-1".into()),
                },
                ThinkingBlock {
                    thinking: "unsigned thought".into(),
                    signature: None,
                },
                ThinkingBlock {
                    thinking: "thought two".into(),
                    signature: Some("sig-2".into()),
                },
            ],
            tool_calls: vec![ToolCallRecord {
                id: "tc1".into(),
                name: "execute_luau".into(),
                input: json!("not-an-object"),
                thought_signature: None,
                status: ToolCallStatus::Done,
                output_preview: String::new(),
                result_content: vec![
                    json!({ "type": "text", "text": "" }),
                    json!({ "type": "text", "text": "x".repeat(MAX_TOOL_RESULT_CHARS + 500) }),
                ],
                is_error: false,
                expanded: false,
            }],
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        // Two consecutive assistant messages without a user turn in between must merge.
        t.messages.push(ChatMessage {
            id: "a2".into(),
            role: "assistant".into(),
            text: "Part 1".into(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });
        t.messages.push(ChatMessage {
            id: "a3".into(),
            role: "assistant".into(),
            text: "Part 2".into(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: Vec::new(),
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        });

        let api = t.to_api_messages(false);
        assert_eq!(api.len(), 4); // user, assistant(a1), user(tool_result), assistant(a2+a3 merged)
        // a1 must contain 2 distinct signed Thinking blocks + Text + ToolUse with coerced object input
        assert_eq!(api[1].content.len(), 4);
        assert!(matches!(&api[1].content[0], ContentBlock::Thinking { thinking, signature } if thinking == "thought one" && signature == "sig-1"));
        assert!(matches!(&api[1].content[1], ContentBlock::Thinking { thinking, signature } if thinking == "thought two" && signature == "sig-2"));
        assert!(matches!(&api[1].content[3], ContentBlock::ToolUse { input, .. } if input.is_object()));
        // ToolResult must drop empty text block and truncate the oversized one.
        match &api[2].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content.len(), 1);
                let txt = content[0]["text"].as_str().unwrap();
                assert!(txt.contains("truncated 500 chars"));
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        // Consecutive assistant messages a2 + a3 merged into one assistant message.
        assert_eq!(api[3].role, "assistant");
        assert_eq!(api[3].content.len(), 2);
    }

    #[test]
    fn retryable_stream_error_classification() {
        assert!(is_retryable_stream_error("api_status_error", ""));
        assert!(is_retryable_stream_error("api_status_error", "HTTP 529"));
        assert!(is_retryable_stream_error("overloaded_error", "Overloaded"));
        assert!(!is_retryable_stream_error("api_status_error", "HTTP 400"));
        assert!(!is_retryable_stream_error("api_status_error", "Quota exceeded"));
        assert!(!is_retryable_stream_error("invalid_request_error", "bad input"));
    }

    #[test]
    fn summarize_tool_content_avoids_duplicate_screenshot_placeholder() {
        let with_note = vec![
            json!({ "type": "image", "mimeType": "image/jpeg", "data": "abc" }),
            json!({ "type": "text", "text": "Captured viewport screenshot (1620x749)." }),
        ];
        assert_eq!(
            summarize_tool_content(&with_note),
            "Captured viewport screenshot (1620x749)."
        );

        let image_only = vec![json!({ "type": "image", "mimeType": "image/jpeg", "data": "abc" })];
        assert_eq!(
            summarize_tool_content(&image_only),
            "Captured viewport screenshot."
        );
    }
}
