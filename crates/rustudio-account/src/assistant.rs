//! Roblox Studio AI Assistant backend client.
//!
//! Protocol verified against live Roblox Studio endpoints:
//! - `POST https://apis.roblox.com/studio-assistant/v1/system-prompt`
//! - `POST https://apis.roblox.com/studio-assistant/v1/conversation`
//! - `GET  https://apis.roblox.com/studio-assistant/v1/threads?placeId=<id>`
//! - `GET  https://apis.roblox.com/credit-metering-service/v1/quotaSummary?product=1`
//! - `wss://realtime-signalr.roblox.com/userhub` (ASP.NET Core SignalR JSON,
//!   `target == "notification"`, `arguments[0] == "AssistantPlugin"`,
//!   `arguments[1]` = JSON `StreamEnvelope` with `requestId`, `sequenceNumber`, `event`).
//!
//! Credentials never leave [`Session`].

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::net::TcpStream;
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::client::IntoClientRequest;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::stream::MaybeTlsStream;
#[cfg(not(target_arch = "wasm32"))]
use tungstenite::{Message as WsMessage, WebSocket};

use crate::{Error, Result, Session};

pub const STUDIO_ASSISTANT_BASE: &str = "https://apis.roblox.com/studio-assistant";
pub const CREDIT_METERING_BASE: &str = "https://apis.roblox.com/credit-metering-service";
pub const REALTIME_USERHUB_HTTP: &str = "https://realtime-signalr.roblox.com/userhub";
pub const REALTIME_USERHUB_WS: &str = "wss://realtime-signalr.roblox.com/userhub";
pub const STUDIO_USER_AGENT: &str =
    "RobloxStudio/WinInet RobloxApp/0.744.0.7441077 (GlobalDist; RobloxDirectDownload)";

/// Default max tokens used by Studio's `FIntConvAIAssistantMaxTokens`.
pub const DEFAULT_MAX_TOKENS: u32 = 16_000;
/// Credit metering product ID for Studio Assistant (`StudioCreditMeteringContextProvider.lua`).
/// (`product=1` is 3D/Cube generation; `product=2` is Studio Assistant.)
pub const ASSISTANT_QUOTA_PRODUCT: u32 = 2;
/// Vision-capable subagent model supported by `/v1/subagent-conversation` on Roblox prod.
pub const VISION_SUBAGENT_MODEL: &str = "gemini-2.5-flash";
/// Fallback vision-capable subagent model if the primary model is unavailable.
pub const VISION_SUBAGENT_FALLBACK_MODEL: &str = "gemini-3-flash-preview";
/// Gap recovery wait before skipping a missing sequence number (`FIntAssistantLLMNotificationGapRecoverySeconds`).
pub const GAP_RECOVERY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssistantMode {
    Agent,
    Plan,
}

impl AssistantMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Plan => "plan",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Plan => "Plan",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmConfig {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            model: "auto".to_string(),
            thinking_mode: Some("auto".to_string()),
            max_tokens: Some(DEFAULT_MAX_TOKENS),
            parallel_tool_calls: None,
            temperature: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking {
        thinking: String,
        #[serde(default)]
        signature: String,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(rename = "thoughtSignature", skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        id: String,
        name: String,
        content: Vec<Value>,
        #[serde(rename = "isError", skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
    },
    #[serde(rename = "image")]
    Image {
        #[serde(rename = "mimeType")]
        mime_type: String,
        data: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiMessage {
    pub role: String,
    pub content: Vec<ContentBlock>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationPayload {
    pub system: String,
    pub llm_config: LlmConfig,
    pub messages: Vec<ApiMessage>,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateConversationRequest {
    pub thread_id: String,
    pub message_id: String,
    pub request_id: String,
    pub conversation: ConversationPayload,
    pub first_message: bool,
    pub use_agentic_mode: bool,
    pub assistant_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_quota_checking: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub universe_id: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemPromptRequest {
    pub model: String,
    pub assistant_mode: String,
    pub is_debug_mode: bool,
    pub tools: Vec<ToolDefinition>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitSettings {
    #[serde(default)]
    pub additional_usage_enabled: bool,
    #[serde(default)]
    pub daily_limit_set: bool,
    #[serde(default)]
    pub daily_limit: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSummary {
    #[serde(default)]
    pub free_trial_daily_allowance: u64,
    #[serde(default)]
    pub free_trial_remaining: u64,
    #[serde(default)]
    pub free_trial_pct_used: f64,
    #[serde(default)]
    pub next_reset_eligible_time: String,
    #[serde(default)]
    pub robux_balance: u64,
    #[serde(default)]
    pub limit_settings: LimitSettings,
    #[serde(default)]
    pub robux_spent_today: u64,
    #[serde(default)]
    pub limit_remaining: u64,
    #[serde(default)]
    pub allowed: bool,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub free_trial_reset_period: String,
    #[serde(default)]
    pub subscription_credit_remaining: u64,
    #[serde(default)]
    pub subscription_credit_allowance: u64,
}

impl QuotaSummary {
    /// Used fraction in `0.0..=1.0`, matching Studio's `UsageFormat.getUsedFraction`.
    pub fn used_fraction(&self) -> f32 {
        if self.free_trial_daily_allowance > 0 {
            let used = self
                .free_trial_daily_allowance
                .saturating_sub(self.free_trial_remaining);
            (used as f32 / self.free_trial_daily_allowance as f32).clamp(0.0, 1.0)
        } else if self.free_trial_pct_used > 0.0 {
            let v = if self.free_trial_pct_used > 1.0 {
                self.free_trial_pct_used / 100.0
            } else {
                self.free_trial_pct_used
            };
            (v as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Rounded percentage used (`0..=100`), matching Studio's `UsageFormat.getPercentUsed`.
    pub fn percent_used(&self) -> u32 {
        (self.used_fraction() * 100.0).round() as u32
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaSummaryWrapper {
    summary: QuotaSummary,
}

/// One decoded `AssistantPlugin` realtime notification payload.
#[derive(Clone, Debug)]
pub struct StreamEnvelope {
    pub request_id: String,
    pub sequence_number: u64,
    pub event: StreamEvent,
}

#[derive(Clone, Debug, Default)]
pub struct StreamMetadata {
    pub model_name: Option<String>,
    pub agentic_mode: Option<bool>,
}

/// Parsed stream events delivered by `apis.roblox.com/studio-assistant/v1/conversation`
/// over Roblox Realtime SignalR (`AssistantPlugin` namespace).
#[derive(Clone, Debug)]
pub enum StreamEvent {
    MessageStart {
        metadata: StreamMetadata,
    },
    ContentStart {
        content_id: usize,
        block_type: String,
        tool_id: Option<String>,
        tool_name: Option<String>,
        thought_signature: Option<String>,
    },
    TextDelta {
        content_id: usize,
        text: String,
    },
    ThinkingDelta {
        content_id: usize,
        thinking: String,
        signature: Option<String>,
    },
    JsonDelta {
        content_id: usize,
        json_delta: String,
    },
    ContentEnd {
        content_id: usize,
    },
    MessageDelta {
        stop_reason: Option<String>,
    },
    Usage {
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cache_read_tokens: Option<u64>,
    },
    MessageStop,
    Error {
        code: String,
        message: String,
    },
    Unknown(Value),
}

impl StreamEvent {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::MessageStop | Self::Error { .. })
    }

    pub fn from_value(v: &Value) -> Self {
        match v.get("type").and_then(|t| t.as_str()) {
            Some("message_start") => {
                let meta = v.get("metadata");
                Self::MessageStart {
                    metadata: StreamMetadata {
                        model_name: meta
                            .and_then(|m| m.get("modelName"))
                            .and_then(|s| s.as_str())
                            .map(str::to_string),
                        agentic_mode: meta
                            .and_then(|m| m.get("agenticMode"))
                            .and_then(|b| b.as_bool()),
                    },
                }
            }
            Some("content_start") | Some("content_block_start") => {
                let content_id = v
                    .get("contentId")
                    .or_else(|| v.get("index"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0) as usize;
                let cb = v
                    .get("contentBlock")
                    .or_else(|| v.get("content_block"))
                    .unwrap_or(&Value::Null);
                let block_type = cb
                    .get("type")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let tool_id = cb.get("id").and_then(|s| s.as_str()).map(str::to_string);
                let tool_name = cb.get("name").and_then(|s| s.as_str()).map(str::to_string);
                let thought_signature = cb
                    .get("thoughtSignature")
                    .or_else(|| cb.get("thought_signature"))
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
                Self::ContentStart {
                    content_id,
                    block_type,
                    tool_id,
                    tool_name,
                    thought_signature,
                }
            }
            Some("content_delta") | Some("content_block_delta") => {
                let content_id = v
                    .get("contentId")
                    .or_else(|| v.get("index"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0) as usize;
                let delta = v.get("delta").unwrap_or(&Value::Null);
                match delta.get("type").and_then(|t| t.as_str()) {
                    Some("text_delta") => Self::TextDelta {
                        content_id,
                        text: delta
                            .get("text")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string(),
                    },
                    Some("thinking_delta") => Self::ThinkingDelta {
                        content_id,
                        thinking: delta
                            .get("thinking")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string(),
                        signature: delta
                            .get("signature")
                            .and_then(|s| s.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                    },
                    Some("signature_delta") => Self::ThinkingDelta {
                        content_id,
                        thinking: String::new(),
                        signature: delta
                            .get("signature")
                            .and_then(|s| s.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                    },
                    Some("json_delta") | Some("input_json_delta") => Self::JsonDelta {
                        content_id,
                        json_delta: delta
                            .get("jsonDelta")
                            .or_else(|| delta.get("partial_json"))
                            .or_else(|| delta.get("json"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string(),
                    },
                    _ => Self::Unknown(v.clone()),
                }
            }
            Some("content_end") | Some("content_block_stop") => {
                let content_id = v
                    .get("contentId")
                    .or_else(|| v.get("index"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0) as usize;
                Self::ContentEnd { content_id }
            }
            Some("message_delta") => {
                let stop_reason = v
                    .get("delta")
                    .and_then(|d| d.get("stopReason").or_else(|| d.get("stop_reason")))
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
                Self::MessageDelta { stop_reason }
            }
            Some("message_stop") => Self::MessageStop,
            Some("error") => {
                let code = v
                    .get("error")
                    .and_then(|e| {
                        e.as_str()
                            .map(str::to_string)
                            .or_else(|| e.get("type").and_then(|s| s.as_str()).map(str::to_string))
                            .or_else(|| e.get("code").and_then(|s| s.as_str()).map(str::to_string))
                    })
                    .unwrap_or_else(|| "server_error".to_string());
                let mut message = v
                    .get("message")
                    .or_else(|| v.pointer("/error/message"))
                    .or_else(|| v.get("errorMessage"))
                    .or_else(|| v.get("details"))
                    .or_else(|| v.get("detail"))
                    .or_else(|| v.pointer("/error/details"))
                    .or_else(|| v.pointer("/error/detail"))
                    .or_else(|| v.get("reason"))
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != code)
                    .unwrap_or("")
                    .to_string();
                if message.is_empty() {
                    if let Some(status) = v
                        .get("statusCode")
                        .or_else(|| v.get("status"))
                        .or_else(|| v.pointer("/error/statusCode"))
                        .or_else(|| v.pointer("/error/status"))
                        .and_then(|n| n.as_u64())
                    {
                        message = format!("HTTP {status}");
                    }
                }
                Self::Error { code, message }
            }
            _ => Self::Unknown(v.clone()),
        }
    }
}

/// Reorders sequenced `AssistantPlugin` events (`0, 1, 2, ...`) with gap recovery.
#[derive(Debug)]
pub struct SequenceBuffer {
    next_seq: u64,
    buffered: BTreeMap<u64, StreamEvent>,
    #[cfg(not(target_arch = "wasm32"))]
    gap_since: Option<Instant>,
    #[cfg(target_arch = "wasm32")]
    gap_since_ms: Option<f64>,
}

impl Default for SequenceBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl SequenceBuffer {
    pub fn new() -> Self {
        Self {
            next_seq: 0,
            buffered: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            gap_since: None,
            #[cfg(target_arch = "wasm32")]
            gap_since_ms: None,
        }
    }

    pub fn push(&mut self, seq: u64, event: StreamEvent) -> Vec<StreamEvent> {
        // Out-of-band terminal error frames occasionally arrive without a sequenceNumber
        // (defaulting to 0) mid-stream; never drop them or the stream will hang until timeout.
        if matches!(event, StreamEvent::Error { .. }) && seq == 0 && self.next_seq > 0 {
            return vec![event];
        }
        if seq < self.next_seq {
            return Vec::new();
        }
        self.buffered.insert(seq, event);
        self.drain_ready()
    }

    /// Advances past a missing sequence number if `GAP_RECOVERY_TIMEOUT` has elapsed.
    pub fn poll_gap_recovery(&mut self) -> Vec<StreamEvent> {
        let timed_out = {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.gap_since
                    .is_some_and(|since| since.elapsed() >= GAP_RECOVERY_TIMEOUT)
            }
            #[cfg(target_arch = "wasm32")]
            {
                self.gap_since_ms.is_some_and(|since| {
                    js_sys::Date::now() - since >= GAP_RECOVERY_TIMEOUT.as_millis() as f64
                })
            }
        };
        if timed_out {
            if let Some((&lowest, _)) = self.buffered.iter().next() {
                self.next_seq = lowest;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.gap_since = None;
                }
                #[cfg(target_arch = "wasm32")]
                {
                    self.gap_since_ms = None;
                }
                return self.drain_ready();
            }
        }
        Vec::new()
    }

    fn drain_ready(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        while let Some(ev) = self.buffered.remove(&self.next_seq) {
            self.next_seq += 1;
            out.push(ev);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.buffered.is_empty() {
            self.gap_since = None;
        } else if self.gap_since.is_none() {
            self.gap_since = Some(Instant::now());
        }
        #[cfg(target_arch = "wasm32")]
        if self.buffered.is_empty() {
            self.gap_since_ms = None;
        } else if self.gap_since_ms.is_none() {
            self.gap_since_ms = Some(js_sys::Date::now());
        }
        out
    }
}

/// Decoded contents of one `\x1e`-delimited SignalR JSON text message.
#[derive(Debug, Default)]
pub struct SignalRFrameBatch {
    pub subscribed: bool,
    pub ping: bool,
    pub envelopes: Vec<StreamEnvelope>,
    pub code_assist: Vec<crate::code_assist::CodeAssistAsyncResponse>,
}

/// Parses one raw SignalR JSON WebSocket text payload (`\x1e`-delimited records).
pub fn parse_signalr_text_frame(raw: &str) -> SignalRFrameBatch {
    let mut batch = SignalRFrameBatch::default();
    for chunk in raw.split('\u{1e}').filter(|c| !c.is_empty()) {
        let Ok(frame) = serde_json::from_str::<Value>(chunk) else {
            continue;
        };
        if frame.get("type").and_then(|v| v.as_u64()) == Some(6) {
            batch.ping = true;
            continue;
        }
        let target = frame.get("target").and_then(|v| v.as_str()).unwrap_or("");
        let Some(args) = frame.get("arguments").and_then(|v| v.as_array()) else {
            continue;
        };
        if target == "lifecycle" || args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
            if args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
                batch.subscribed = true;
            }
            continue;
        }
        if target == "notification" {
            if let Some(env) = parse_assistant_notification(args) {
                batch.envelopes.push(env);
            } else if let Some(ca) = crate::code_assist::parse_code_assist_notification(args) {
                batch.code_assist.push(ca);
            }
        }
    }
    batch
}

/// SignalR connection to Roblox's `realtime-signalr.roblox.com/userhub` for
/// receiving `NotificationService` events (including `AssistantPlugin` streams).
#[cfg(not(target_arch = "wasm32"))]
pub struct RealtimeConnection {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    subscribed: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl RealtimeConnection {
    /// Connects to `wss://realtime-signalr.roblox.com/userhub` using the signed-in session.
    pub fn connect(session: &Session) -> Result<Self> {
        let cookie_hdr = session.cookie().header();
        let ws_url = match session.post_csrf_with(
            &format!("{REALTIME_USERHUB_HTTP}/negotiate?negotiateVersion=1"),
            "application/json",
            b"{}",
            &[("User-Agent", STUDIO_USER_AGENT)],
        ) {
            Ok((200, body)) => {
                if let Ok(v) = serde_json::from_str::<Value>(&body) {
                    if let Some(tok) = v.get("connectionToken").and_then(|t| t.as_str()) {
                        format!("{REALTIME_USERHUB_WS}?id={tok}")
                    } else if let Some(id) = v.get("connectionId").and_then(|t| t.as_str()) {
                        format!("{REALTIME_USERHUB_WS}?id={id}")
                    } else {
                        REALTIME_USERHUB_WS.to_string()
                    }
                } else {
                    REALTIME_USERHUB_WS.to_string()
                }
            }
            _ => REALTIME_USERHUB_WS.to_string(),
        };

        let mut req = ws_url
            .into_client_request()
            .map_err(|_| Error::new("Realtime: invalid WebSocket URL"))?;
        for (k, v) in [
            ("Cookie", cookie_hdr),
            ("User-Agent", STUDIO_USER_AGENT.to_string()),
        ] {
            req.headers_mut().insert(
                tungstenite::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse()
                    .map_err(|_| Error::new("Realtime: invalid header"))?,
            );
        }
        let (socket, _) = tungstenite::connect(req).map_err(|e| match e {
            tungstenite::Error::Http(r) => Error::new(format!(
                "Realtime: SignalR handshake refused (HTTP {})",
                r.status().as_u16()
            )),
            other => Error::new(format!("Realtime: SignalR connection failed ({other})")),
        })?;

        let mut conn = Self {
            socket,
            subscribed: false,
        };
        conn.send_raw(&json!({ "protocol": "json", "version": 1 }))?;
        Ok(conn)
    }

    pub fn is_subscribed(&self) -> bool {
        self.subscribed
    }

    pub fn set_read_timeout(&mut self, dur: Option<Duration>) {
        match self.socket.get_mut() {
            MaybeTlsStream::Plain(s) => {
                let _ = s.set_read_timeout(dur);
            }
            MaybeTlsStream::Rustls(s) => {
                let _ = s.sock.set_read_timeout(dur);
            }
            _ => {}
        }
    }

    pub fn send_raw(&mut self, val: &Value) -> Result<()> {
        self.socket
            .send(WsMessage::Text(format!("{val}\u{1e}").into()))
            .map_err(|_| Error::new("Realtime: send failed"))
    }

    pub fn keepalive(&mut self) -> Result<()> {
        self.send_raw(&json!({ "type": 6 }))
    }

    pub fn close(&mut self) {
        let _ = self.socket.close(None);
    }

    /// Reads any available SignalR frames and extracts `AssistantPlugin` stream envelopes.
    /// Automatically replies to SignalR ping frames (`{"type":6}`) and tracks subscription state.
    pub fn poll_assistant_events(&mut self) -> Result<Vec<StreamEnvelope>> {
        let frames = self.read_frames()?;
        let mut out = Vec::new();
        for frame in frames {
            if frame.get("type").and_then(|v| v.as_u64()) == Some(6) {
                let _ = self.keepalive();
                continue;
            }
            let target = frame.get("target").and_then(|v| v.as_str()).unwrap_or("");
            let Some(args) = frame.get("arguments").and_then(|v| v.as_array()) else {
                continue;
            };
            if target == "lifecycle" || args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
                if args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
                    self.subscribed = true;
                }
                continue;
            }
            if target == "notification" {
                if let Some(env) = parse_assistant_notification(args) {
                    out.push(env);
                }
            }
        }
        Ok(out)
    }

    /// Reads any available SignalR frames and extracts `CodeAssistNotification` payloads.
    /// Automatically replies to SignalR ping frames (`{"type":6}`) and tracks subscription state.
    pub fn poll_code_assist_events(
        &mut self,
    ) -> Result<Vec<crate::code_assist::CodeAssistAsyncResponse>> {
        let frames = self.read_frames()?;
        let mut out = Vec::new();
        for frame in frames {
            if frame.get("type").and_then(|v| v.as_u64()) == Some(6) {
                let _ = self.keepalive();
                continue;
            }
            let target = frame.get("target").and_then(|v| v.as_str()).unwrap_or("");
            let Some(args) = frame.get("arguments").and_then(|v| v.as_array()) else {
                continue;
            };
            if target == "lifecycle" || args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
                if args.first().and_then(|v| v.as_str()) == Some("Subscribed") {
                    self.subscribed = true;
                }
                continue;
            }
            if target == "notification" {
                if let Some(ev) = crate::code_assist::parse_code_assist_notification(args) {
                    out.push(ev);
                }
            }
        }
        Ok(out)
    }

    pub fn read_frames(&mut self) -> Result<Vec<Value>> {
        match self.socket.read() {
            Ok(WsMessage::Text(s)) => s
                .split('\u{1e}')
                .filter(|chunk| !chunk.is_empty())
                .map(|chunk| {
                    serde_json::from_str(chunk)
                        .map_err(|_| Error::new("Realtime: invalid JSON frame"))
                })
                .collect(),
            Ok(WsMessage::Ping(p)) => {
                let _ = self.socket.send(WsMessage::Pong(p));
                Ok(Vec::new())
            }
            Ok(WsMessage::Close(_)) => Err(Error::new("Realtime: connection closed")),
            Ok(_) => Ok(Vec::new()),
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(Vec::new())
            }
            Err(_) => Err(Error::new("Realtime: receive failed")),
        }
    }
}

/// Parses SignalR `notification` arguments: `["AssistantPlugin", "<detail JSON>", "<meta>"]`.
pub fn parse_assistant_notification(args: &[Value]) -> Option<StreamEnvelope> {
    let namespace = args.first()?.as_str()?;
    if namespace != "AssistantPlugin" {
        return None;
    }
    let detail_raw = args.get(1)?.as_str()?;
    let detail: Value = serde_json::from_str(detail_raw).ok()?;
    let request_id = detail.get("requestId")?.as_str()?.to_string();
    let sequence_number = detail
        .get("sequenceNumber")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let event = detail
        .get("event")
        .map(StreamEvent::from_value)
        .unwrap_or_else(|| StreamEvent::Unknown(detail.clone()));
    Some(StreamEnvelope {
        request_id,
        sequence_number,
        event,
    })
}

/// Fetches the current user's Assistant credit/quota summary (`product=2` for Studio Assistant).
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_quota_summary(session: &Session, product: u32) -> Result<QuotaSummary> {
    let url = format!("{CREDIT_METERING_BASE}/v1/quotaSummary?product={product}");
    let (status, body) = session.get_with_headers(&url, &[("User-Agent", STUDIO_USER_AGENT)])?;
    parse_quota_summary_response(status, &body)
}

/// Fetches Roblox's official Studio Assistant system prompt tailored to `req.tools` and `req.assistant_mode`.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_system_prompt(session: &Session, req: &SystemPromptRequest) -> Result<String> {
    let url = format!("{STUDIO_ASSISTANT_BASE}/v1/system-prompt");
    let body = serde_json::to_vec(req)?;
    let (status, text) = session.post_csrf_with(
        &url,
        "application/json",
        &body,
        &[("User-Agent", STUDIO_USER_AGENT)],
    )?;
    parse_system_prompt_response(status, text)
}

/// Starts one Assistant conversation turn. Responses stream asynchronously via [`RealtimeConnection`].
#[cfg(not(target_arch = "wasm32"))]
pub fn send_conversation(session: &Session, req: &CreateConversationRequest) -> Result<()> {
    send_conversation_to(session, req, false)
}

/// Starts one Assistant subagent conversation turn (`/v1/subagent-conversation`).
#[cfg(not(target_arch = "wasm32"))]
pub fn send_subagent_conversation(session: &Session, req: &CreateConversationRequest) -> Result<()> {
    send_conversation_to(session, req, true)
}

#[cfg(not(target_arch = "wasm32"))]
fn send_conversation_to(
    session: &Session,
    req: &CreateConversationRequest,
    subagent: bool,
) -> Result<()> {
    let endpoint = if subagent {
        "v1/subagent-conversation"
    } else {
        "v1/conversation"
    };
    let url = format!("{STUDIO_ASSISTANT_BASE}/{endpoint}");
    let body = serde_json::to_vec(req)?;
    let (status, text) = session.post_csrf_with_timeout(
        &url,
        "application/json",
        &body,
        &[("User-Agent", STUDIO_USER_AGENT)],
        Some(Duration::from_secs(30)),
    )?;
    check_conversation_status(status, &text)
}

/// Lists cloud-stored Assistant threads for a published Roblox place.
#[cfg(not(target_arch = "wasm32"))]
pub fn list_cloud_threads(session: &Session, place_id: u64, limit: u32) -> Result<Value> {
    let url = format!("{STUDIO_ASSISTANT_BASE}/v1/threads?placeId={place_id}&limit={limit}");
    let (status, body) = session.get_with_headers(&url, &[("User-Agent", STUDIO_USER_AGENT)])?;
    if status != 200 {
        return Err(Error::new(format!(
            "Assistant threads list failed (HTTP {status}): {}",
            truncate_err(&body)
        )));
    }
    Ok(serde_json::from_str(&body)?)
}

/// Negotiates a Roblox Realtime SignalR WebSocket path (`/userhub?id=...`) on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub async fn negotiate_realtime_path_async(session: &Session) -> Result<String> {
    let url = format!("{REALTIME_USERHUB_HTTP}/negotiate?negotiateVersion=1");
    let res = session
        .post_csrf_async(&url, "application/json", b"{}", &[("User-Agent", STUDIO_USER_AGENT)])
        .await;
    if let Ok((200, body)) = res {
        if let Ok(v) = serde_json::from_str::<Value>(&body) {
            if let Some(tok) = v.get("connectionToken").and_then(|t| t.as_str()) {
                return Ok(format!("/userhub?id={tok}"));
            }
            if let Some(id) = v.get("connectionId").and_then(|t| t.as_str()) {
                return Ok(format!("/userhub?id={id}"));
            }
        }
    }
    Ok("/userhub".to_string())
}

/// Browser (`wasm32`) async quota summary fetch (`product=2` for Studio Assistant).
#[cfg(target_arch = "wasm32")]
pub async fn fetch_quota_summary_async(session: &Session, product: u32) -> Result<QuotaSummary> {
    let url = format!("{CREDIT_METERING_BASE}/v1/quotaSummary?product={product}");
    let cookie = session.cookie_value();
    let r = crate::web::web_http::rbx_fetch_with_headers(
        "GET",
        &url,
        Some(&cookie),
        None,
        None,
        None,
        &[("User-Agent", STUDIO_USER_AGENT)],
    )
    .await?;
    parse_quota_summary_response(r.status, &r.text())
}

/// Browser (`wasm32`) async system prompt fetch.
#[cfg(target_arch = "wasm32")]
pub async fn fetch_system_prompt_async(
    session: &Session,
    req: &SystemPromptRequest,
) -> Result<String> {
    let url = format!("{STUDIO_ASSISTANT_BASE}/v1/system-prompt");
    let body = serde_json::to_vec(req)?;
    let (status, text) = session
        .post_csrf_async(
            &url,
            "application/json",
            &body,
            &[("User-Agent", STUDIO_USER_AGENT)],
        )
        .await?;
    parse_system_prompt_response(status, text)
}

/// Browser (`wasm32`) async Assistant conversation turn.
#[cfg(target_arch = "wasm32")]
pub async fn send_conversation_async(
    session: &Session,
    req: &CreateConversationRequest,
) -> Result<()> {
    send_conversation_async_to(session, req, false).await
}

/// Browser (`wasm32`) async Assistant subagent turn (`/v1/subagent-conversation`).
#[cfg(target_arch = "wasm32")]
pub async fn send_subagent_conversation_async(
    session: &Session,
    req: &CreateConversationRequest,
) -> Result<()> {
    send_conversation_async_to(session, req, true).await
}

#[cfg(target_arch = "wasm32")]
async fn send_conversation_async_to(
    session: &Session,
    req: &CreateConversationRequest,
    subagent: bool,
) -> Result<()> {
    let endpoint = if subagent {
        "v1/subagent-conversation"
    } else {
        "v1/conversation"
    };
    let url = format!("{STUDIO_ASSISTANT_BASE}/{endpoint}");
    let body = serde_json::to_vec(req)?;
    let (status, text) = session
        .post_csrf_async(
            &url,
            "application/json",
            &body,
            &[("User-Agent", STUDIO_USER_AGENT)],
        )
        .await?;
    check_conversation_status(status, &text)
}

fn parse_quota_summary_response(status: u16, body: &str) -> Result<QuotaSummary> {
    if status != 200 {
        return Err(Error::new(format!(
            "Assistant quota check failed (HTTP {status})"
        )));
    }
    let wrapper: QuotaSummaryWrapper = serde_json::from_str(body)?;
    Ok(wrapper.summary)
}

fn parse_system_prompt_response(status: u16, text: String) -> Result<String> {
    if status != 200 {
        return Err(Error::new(format!(
            "Assistant system-prompt request failed (HTTP {status}): {}",
            truncate_err(&text)
        )));
    }
    // The endpoint returns plain text (or JSON-quoted string). Handle both gracefully.
    if text.starts_with('"') {
        if let Ok(s) = serde_json::from_str::<String>(&text) {
            return Ok(s);
        }
    }
    Ok(text)
}

fn check_conversation_status(status: u16, text: &str) -> Result<()> {
    match status {
        200 | 202 | 204 => Ok(()),
        401 => Err(Error::new(
            "Assistant authentication failed (HTTP 401): please sign in again.",
        )),
        429 => {
            if text.contains("Quota Exceeded") || text.contains("Quota Checking Failed") {
                Err(Error::new("Roblox Assistant quota exceeded."))
            } else {
                Err(Error::new(
                    "Roblox Assistant rate limit reached (HTTP 429). Please wait a moment.",
                ))
            }
        }
        _ => Err(Error::new(format!(
            "Roblox Assistant request failed (HTTP {status}): {}",
            truncate_err(text)
        ))),
    }
}

fn truncate_err(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= 240 {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..240])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_buffer_reorders_frames() {
        let mut buf = SequenceBuffer::new();
        assert!(buf.push(2, StreamEvent::MessageStop).is_empty());
        assert!(buf
            .push(
                1,
                StreamEvent::TextDelta {
                    content_id: 0,
                    text: "world".into()
                }
            )
            .is_empty());
        let drained = buf.push(
            0,
            StreamEvent::TextDelta {
                content_id: 0,
                text: "hello ".into(),
            },
        );
        assert_eq!(drained.len(), 3);
        assert!(matches!(&drained[0], StreamEvent::TextDelta { text, .. } if text == "hello "));
        assert!(matches!(&drained[1], StreamEvent::TextDelta { text, .. } if text == "world"));
        assert!(matches!(&drained[2], StreamEvent::MessageStop));
    }

    #[test]
    fn parses_real_signalr_notification_envelope() {
        let args = vec![
            json!("AssistantPlugin"),
            json!(r#"{"event":{"type":"content_delta","contentId":0,"delta":{"type":"json_delta","jsonDelta":"{}"}},"sequenceNumber":2,"requestId":"req-1"}"#),
            json!("0"),
        ];
        let env = parse_assistant_notification(&args).expect("should parse");
        assert_eq!(env.request_id, "req-1");
        assert_eq!(env.sequence_number, 2);
        assert!(matches!(
            env.event,
            StreamEvent::JsonDelta {
                content_id: 0,
                ref json_delta
            } if json_delta == "{}"
        ));
    }

    #[test]
    fn parses_signature_delta_and_out_of_band_error() {
        let ev = StreamEvent::from_value(&json!({
            "type": "content_block_delta",
            "index": 1,
            "delta": { "type": "signature_delta", "signature": "sig-abc" }
        }));
        assert!(matches!(
            ev,
            StreamEvent::ThinkingDelta {
                content_id: 1,
                ref thinking,
                signature: Some(ref s),
            } if thinking.is_empty() && s == "sig-abc"
        ));

        let err_ev = StreamEvent::from_value(&json!({
            "type": "error",
            "error": "api_status_error",
            "statusCode": 529
        }));
        assert!(matches!(
            err_ev,
            StreamEvent::Error {
                ref code,
                ref message,
            } if code == "api_status_error" && message == "HTTP 529"
        ));

        let mut buf = SequenceBuffer::new();
        assert_eq!(
            buf.push(
                0,
                StreamEvent::TextDelta {
                    content_id: 0,
                    text: "hi".into()
                }
            )
            .len(),
            1
        );
        // Out-of-band error arriving with sequence 0 after next_seq > 0 must not be dropped.
        let drained = buf.push(
            0,
            StreamEvent::Error {
                code: "api_status_error".into(),
                message: String::new(),
            },
        );
        assert_eq!(drained.len(), 1);
        assert!(matches!(&drained[0], StreamEvent::Error { code, .. } if code == "api_status_error"));
    }

    #[test]
    #[ignore = "live Roblox Studio Assistant two-turn tool-calling round-trip probe"]
    fn probe_live_roundtrip() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        println!(
            "Signed in as {} (@{}, id={})",
            session.profile.display_name, session.profile.name, session.profile.id
        );

        let quota = fetch_quota_summary(&session, ASSISTANT_QUOTA_PRODUCT).expect("quota failed");
        println!(
            "Quota: {}/{} remaining (allowed={}, reset={})",
            quota.free_trial_remaining,
            quota.free_trial_daily_allowance,
            quota.allowed,
            quota.next_reset_eligible_time
        );

        let place_id = std::env::var("RUSTUDIO_TEST_PLACE_ID")
            .expect("set RUSTUDIO_TEST_PLACE_ID for the live probe")
            .parse::<u64>().expect("expected a numeric place ID");
        let threads = list_cloud_threads(&session, place_id, 5);
        println!("Cloud threads for place: {:?}", threads.map(|v| v.to_string()));

        let mut rt = RealtimeConnection::connect(&session).expect("SignalR connect failed");
        rt.set_read_timeout(Some(Duration::from_millis(500)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !rt.is_subscribed() && Instant::now() < deadline {
            let _ = rt.poll_assistant_events();
        }
        println!("SignalR subscribed={}", rt.is_subscribed());

        let tools = vec![ToolDefinition {
            name: "get_studio_state".into(),
            description: "Returns the current Studio state.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
        }];

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let thread_id = format!("rustudio-probe-{ts}");
        let mut messages = vec![ApiMessage {
            role: "user".into(),
            content: vec![ContentBlock::Text {
                text: "Call get_studio_state once, then reply with the place name.".into(),
            }],
        }];

        let mut agentic_mode = false;
        for turn in 1..=2 {
            let req_id = format!("rustudio-req-{turn}-{ts}");
            let req = CreateConversationRequest {
                thread_id: thread_id.clone(),
                message_id: format!("msg-{turn}-{ts}"),
                request_id: req_id.clone(),
                conversation: ConversationPayload {
                    system: String::new(),
                    llm_config: LlmConfig {
                        max_tokens: Some(512),
                        ..Default::default()
                    },
                    messages: messages.clone(),
                    tools: tools.clone(),
                },
                first_message: turn == 1,
                use_agentic_mode: if turn == 1 { false } else { agentic_mode },
                assistant_mode: AssistantMode::Agent.as_str().into(),
                new_quota_checking: Some(true),
                place_id: None,
                universe_id: None,
            };
            send_conversation(&session, &req).expect("send_conversation failed");
            println!("--- Turn {turn} sent (first={}, agentic={}) ---", req.first_message, req.use_agentic_mode);

            let mut seq_buf = SequenceBuffer::new();
            let mut blocks: Vec<ContentBlock> = Vec::new();
            let mut cur_kind = String::new();
            let mut cur_text = String::new();
            let mut cur_sig = String::new();
            let mut cur_tool: Option<(String, String, Option<String>, String)> = None;
            let mut stop_reason: Option<String> = None;
            let mut done = false;
            let turn_deadline = Instant::now() + Duration::from_secs(30);

            while !done && Instant::now() < turn_deadline {
                for env in rt.poll_assistant_events().expect("poll failed") {
                    if env.request_id != req_id {
                        continue;
                    }
                    for ev in seq_buf.push(env.sequence_number, env.event) {
                        println!("  ev: {ev:?}");
                        match ev {
                            StreamEvent::MessageStart { metadata } => {
                                if let Some(am) = metadata.agentic_mode {
                                    agentic_mode = am;
                                }
                            }
                            StreamEvent::ContentStart {
                                block_type,
                                tool_id,
                                tool_name,
                                thought_signature,
                                ..
                            } => {
                                cur_kind = block_type;
                                cur_text.clear();
                                cur_sig.clear();
                                if cur_kind == "tool_use" {
                                    cur_tool = Some((
                                        tool_id.unwrap_or_default(),
                                        tool_name.unwrap_or_default(),
                                        thought_signature,
                                        String::new(),
                                    ));
                                }
                            }
                            StreamEvent::TextDelta { text, .. } => cur_text.push_str(&text),
                            StreamEvent::ThinkingDelta { thinking, signature, .. } => {
                                cur_text.push_str(&thinking);
                                if let Some(s) = signature {
                                    cur_sig.push_str(&s);
                                }
                            }
                            StreamEvent::JsonDelta { json_delta, .. } => {
                                if let Some((_, _, _, ref mut buf)) = cur_tool {
                                    buf.push_str(&json_delta);
                                }
                            }
                            StreamEvent::ContentEnd { .. } => match cur_kind.as_str() {
                                "text" => blocks.push(ContentBlock::Text {
                                    text: std::mem::take(&mut cur_text),
                                }),
                                "thinking" => blocks.push(ContentBlock::Thinking {
                                    thinking: std::mem::take(&mut cur_text),
                                    signature: std::mem::take(&mut cur_sig),
                                }),
                                "tool_use" => {
                                    if let Some((id, name, thought_signature, raw)) = cur_tool.take() {
                                        let input = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
                                        blocks.push(ContentBlock::ToolUse {
                                            id,
                                            name,
                                            input,
                                            thought_signature,
                                        });
                                    }
                                }
                                _ => {}
                            },
                            StreamEvent::MessageDelta { stop_reason: sr } => {
                                if sr.is_some() {
                                    stop_reason = sr;
                                }
                            }
                            StreamEvent::MessageStop | StreamEvent::Error { .. } => {
                                done = true;
                            }
                            StreamEvent::Usage { .. } | StreamEvent::Unknown(_) => {}
                        }
                    }
                }
            }
            println!("Turn {turn} complete: stop_reason={stop_reason:?}, blocks={blocks:?}");
            assert!(done, "turn {turn} timed out");
            let tool_calls: Vec<(String, String)> = blocks
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, name, .. } => Some((id.clone(), name.clone())),
                    _ => None,
                })
                .collect();
            messages.push(ApiMessage {
                role: "assistant".into(),
                content: blocks,
            });
            if stop_reason.as_deref() == Some("tool_use") && !tool_calls.is_empty() {
                let results = tool_calls
                    .into_iter()
                    .map(|(id, name)| ContentBlock::ToolResult {
                        id,
                        name,
                        content: vec![json!({
                            "type": "text",
                            "text": "{\"mode\":\"Edit\",\"placeName\":\"RustudioTestBaseplate\"}"
                        })],
                        is_error: Some(false),
                    })
                    .collect();
                messages.push(ApiMessage {
                    role: "user".into(),
                    content: results,
                });
            } else {
                break;
            }
        }
        rt.close();
    }

    #[test]
    #[ignore = "live Roblox Studio Assistant vision subagent probe"]
    fn probe_live_vision() {
        let (cookie, _) = crate::session::load_cookie(true)
            .expect("load_cookie failed")
            .expect("no signed-in cookie");
        let session = Session::validate(cookie).expect("Session::validate failed");
        // 128x128 solid bright red (#FF0000) PNG, base64-encoded.
        let red_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAIAAAACACAIAAABMXPacAAABLUlEQVR4nO3TMREAMAwDsST8ObcwtLwIePjzvol0dD0F0HoAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAJgBcAKgBUAKwBWAKwAWAGwAmAFwAqAFQArAFYArABYAbACYAXACoAVACsAVgCsAFgBsAKM9QHP4QH/xCXf5QAAAABJRU5ErkJggg==";

        let mut rt = RealtimeConnection::connect(&session).expect("SignalR connect failed");
        rt.set_read_timeout(Some(Duration::from_millis(500)));
        let sub_deadline = Instant::now() + Duration::from_secs(5);
        while !rt.is_subscribed() && Instant::now() < sub_deadline {
            let _ = rt.poll_assistant_events();
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        let req_id = format!("rustudio-vis-red-{ts}");
        let req = CreateConversationRequest {
            thread_id: format!("rustudio-vis-thread-{ts}"),
            message_id: format!("msg-vis-{ts}"),
            request_id: req_id.clone(),
            conversation: ConversationPayload {
                system: "Describe concisely what color is shown in the image.".into(),
                llm_config: LlmConfig {
                    model: VISION_SUBAGENT_MODEL.into(),
                    thinking_mode: None,
                    max_tokens: Some(128),
                    ..Default::default()
                },
                messages: vec![ApiMessage {
                    role: "user".into(),
                    content: vec![
                        ContentBlock::Image {
                            mime_type: "image/png".into(),
                            data: red_png_b64.into(),
                        },
                        ContentBlock::Text {
                            text: "What solid color is this image? Reply with just the color name.".into(),
                        },
                    ],
                }],
                tools: vec![],
            },
            first_message: true,
            use_agentic_mode: false,
            assistant_mode: AssistantMode::Agent.as_str().into(),
            new_quota_checking: Some(true),
            place_id: None,
            universe_id: None,
        };
        send_subagent_conversation(&session, &req).expect("send_subagent_conversation failed");
        let mut seq_buf = SequenceBuffer::new();
        let mut text = String::new();
        let mut done = false;
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done && Instant::now() < deadline {
            for env in rt.poll_assistant_events().expect("poll failed") {
                if env.request_id != req_id {
                    continue;
                }
                for ev in seq_buf.push(env.sequence_number, env.event) {
                    match ev {
                        StreamEvent::TextDelta { text: t, .. } => text.push_str(&t),
                        StreamEvent::Error { code, message } => {
                            panic!("Vision subagent error {code}: {message}");
                        }
                        StreamEvent::MessageStop => done = true,
                        _ => {}
                    }
                }
            }
        }
        rt.close();
        println!("Vision response: {text}");
        assert!(done, "vision probe timed out");
        assert!(
            text.to_ascii_lowercase().contains("red"),
            "expected 'red' in vision response, got: {text}"
        );
    }
}
