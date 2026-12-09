//! Bring-Your-Own-Key (BYOK) LLM providers for Rustudio AI Assistant.
//!
//! Supports:
//! - Anthropic Messages API (`claude-sonnet-4-6`, `claude-opus-4-6`, `claude-haiku-4-5`, or any custom model)
//! - OpenAI & OpenAI-compatible Chat Completions (`gpt-5.4`, `gpt-5.4-mini`, `gpt-4.1`, OpenRouter, Ollama, etc.)
//! - Google Gemini (`gemini-2.5-pro`, `gemini-2.5-flash`, `gemini-3-flash-preview`, or any custom model)
//!
//! Works on BOTH native desktop (`ureq` streaming) and browser `wasm32` (`window.fetch` SSE streaming).
//! API keys are persisted separately from chat threads (with `0600` permissions on Unix) and never logged.

use std::collections::HashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as J};

use rustudio_account::assistant::{
    ApiMessage, ContentBlock, StreamEvent, StreamMetadata, ToolDefinition,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssistantProvider {
    #[default]
    Roblox,
    Anthropic,
    OpenAI,
    Gemini,
    ChatGPT,
}

impl AssistantProvider {
    pub const ALL: [Self; 5] = [Self::Roblox, Self::Anthropic, Self::OpenAI, Self::Gemini, Self::ChatGPT];

    pub fn label(self) -> &'static str {
        match self {
            Self::Roblox => "Roblox",
            Self::Anthropic => "Anthropic",
            Self::OpenAI => "OpenAI",
            Self::Gemini => "Gemini",
            Self::ChatGPT => "ChatGPT",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Roblox => "Roblox Assistant",
            Self::Anthropic => "Anthropic",
            Self::OpenAI => "OpenAI / Compatible",
            Self::Gemini => "Google Gemini",
            Self::ChatGPT => "ChatGPT Plan",
        }
    }

    pub fn env_var(self) -> Option<&'static str> {
        match self {
            Self::Roblox | Self::ChatGPT => None,
            Self::Anthropic => Some("ANTHROPIC_API_KEY"),
            Self::OpenAI => Some("OPENAI_API_KEY"),
            Self::Gemini => Some("GEMINI_API_KEY"),
        }
    }

    pub fn credentials_help(self) -> String {
        if self == Self::ChatGPT {
            "Use Continue with ChatGPT in AI Assistant settings.".into()
        } else {
            format!("Add your {} API key in AI Assistant settings.", self.display_name())
        }
    }

    pub fn is_byok(self) -> bool {
        !matches!(self, Self::Roblox)
    }
}

/// Effort values use the Responses API's wire spelling, not UI labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
}

impl ReasoningEffort {
    const ORDER: [Self; 8] = [
        Self::None, Self::Minimal, Self::Low, Self::Medium, Self::High,
        Self::XHigh, Self::Max, Self::Ultra,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Minimal => "Minimal",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::XHigh => "XHigh",
            Self::Max => "Max",
            Self::Ultra => "Ultra",
        }
    }

    fn wire(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }
}

/// Conservative fallback for exact model IDs documented by the Responses API.
/// https://developers.openai.com/api/docs/guides/deployment-checklist
/// https://developers.openai.com/api/docs/models/gpt-6.1-sol
pub fn known_chatgpt_efforts(model: &str) -> &'static [ReasoningEffort] {
    use ReasoningEffort::{High, Low, Max, Medium, None, XHigh};
    match model {
        "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-sol" => &[Low, Medium, High, XHigh, Max],
        "gpt-6.1-terra" | "gpt-6-luna" => &[None, Low, Medium, High, XHigh, Max],
        _ => &[],
    }
}

fn catalog_chatgpt_efforts(row: &J, model: &str) -> Vec<ReasoningEffort> {
    let Some(raw) = row.get("supported_reasoning_efforts").and_then(J::as_array) else {
        return known_chatgpt_efforts(model).to_vec();
    };
    // If an account-specific list is present (including an empty list), prefer it.
    // Unknown future strings do not leak into inference parameters.
    ReasoningEffort::ORDER.iter().copied().filter(|effort| raw.iter().any(|v| {
        v.as_str().or_else(|| v["reasoning_effort"].as_str()) == Some(effort.wire())
    })).collect()
}

/// One model discovered dynamically from a provider's `/models` endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub reasoning_efforts: Vec<ReasoningEffort>,
}

/// Best-known context window (tokens) for a provider + model ID when `/models` does not report one.
pub fn known_context_window(provider: AssistantProvider, model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    match provider {
        AssistantProvider::Roblox => 128_000,
        AssistantProvider::Anthropic => {
            if m.contains("1m") {
                1_000_000
            } else {
                200_000
            }
        }
        AssistantProvider::Gemini => {
            if m.contains("1.5-pro") {
                2_097_152
            } else {
                1_048_576
            }
        }
        AssistantProvider::OpenAI | AssistantProvider::ChatGPT => {
            if m.contains("gpt-4.1") {
                1_047_576
            } else if m.contains("gpt-5") {
                400_000
            } else if m.starts_with("o1")
                || m.starts_with("o3")
                || m.starts_with("o4")
                || m.contains("/o1")
                || m.contains("/o3")
                || m.contains("/o4")
            {
                200_000
            } else if m.contains("claude") {
                200_000
            } else if m.contains("gemini") {
                1_048_576
            } else if m.contains("deepseek") {
                128_000
            } else if m.contains("gpt-4o") || m.contains("gpt-4-turbo") {
                128_000
            } else if m.contains("qwen") || m.contains("llama-3") || m.contains("mistral") {
                131_072
            } else if m.starts_with("gpt-4") {
                8_192
            } else {
                128_000
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ByokConfig {
    pub provider: AssistantProvider,
    pub anthropic_api_key: String,
    pub anthropic_model: String,
    pub openai_api_key: String,
    pub openai_model: String,
    pub openai_base_url: String,
    pub gemini_api_key: String,
    pub gemini_model: String,
    pub chatgpt_model: String,
    pub chatgpt_effort_by_model: HashMap<String, ReasoningEffort>,
    // Chosen and validated by the editor when a turn starts; never loaded from disk.
    #[serde(skip)]
    pub chatgpt_request_effort: Option<ReasoningEffort>,
}

impl Default for ByokConfig {
    fn default() -> Self {
        Self {
            provider: AssistantProvider::Roblox,
            anthropic_api_key: String::new(),
            anthropic_model: String::new(),
            openai_api_key: String::new(),
            openai_model: String::new(),
            openai_base_url: "https://api.openai.com/v1".into(),
            gemini_api_key: String::new(),
            gemini_model: String::new(),
            chatgpt_model: String::new(),
            chatgpt_effort_by_model: HashMap::new(),
            chatgpt_request_effort: None,
        }
    }
}

impl ByokConfig {
    pub fn active_model(&self) -> &str {
        match self.provider {
            AssistantProvider::Roblox => "auto",
            AssistantProvider::Anthropic => self.anthropic_model.trim(),
            AssistantProvider::OpenAI => self.openai_model.trim(),
            AssistantProvider::Gemini => self.gemini_model.trim(),
            AssistantProvider::ChatGPT => self.chatgpt_model.trim(),
        }
    }

    pub fn chatgpt_effort(&self, supported: &[ReasoningEffort]) -> Option<ReasoningEffort> {
        self.chatgpt_effort_by_model.get(self.chatgpt_model.trim()).copied()
            .filter(|effort| supported.contains(effort))
    }

    pub fn set_chatgpt_effort(&mut self, effort: Option<ReasoningEffort>) {
        let model = self.chatgpt_model.trim();
        if !model.is_empty() {
            if let Some(effort) = effort {
                self.chatgpt_effort_by_model.insert(model.to_owned(), effort);
            } else {
                self.chatgpt_effort_by_model.remove(model);
            }
        }
    }

    pub fn model_for(&self, provider: AssistantProvider) -> &str {
        match provider {
            AssistantProvider::Roblox => "auto",
            AssistantProvider::Anthropic => self.anthropic_model.trim(),
            AssistantProvider::OpenAI => self.openai_model.trim(),
            AssistantProvider::Gemini => self.gemini_model.trim(),
            AssistantProvider::ChatGPT => self.chatgpt_model.trim(),
        }
    }

    pub fn set_model_for(&mut self, provider: AssistantProvider, model: String) {
        match provider {
            AssistantProvider::Roblox => {}
            AssistantProvider::Anthropic => self.anthropic_model = model,
            AssistantProvider::OpenAI => self.openai_model = model,
            AssistantProvider::Gemini => self.gemini_model = model,
            AssistantProvider::ChatGPT => self.chatgpt_model = model,
        }
    }

    /// Whether `provider` has a configured key (or local OpenAI-compatible URL).
    pub fn has_credentials_for(&self, provider: AssistantProvider) -> bool {
        match provider {
            AssistantProvider::Roblox => false,
            AssistantProvider::ChatGPT => {
                #[cfg(all(unix, not(target_arch = "wasm32")))]
                { super::chatgpt_auth::connected() }
                #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
                { false }
            },
            AssistantProvider::OpenAI => {
                if self.effective_api_key(AssistantProvider::OpenAI).is_some() {
                    return true;
                }
                let base = self.openai_base_url.trim().to_ascii_lowercase();
                base.starts_with("http://localhost")
                    || base.starts_with("http://127.0.0.1")
                    || base.starts_with("http://[::1]")
            }
            other => self.effective_api_key(other).is_some(),
        }
    }

    /// Stable fingerprint of a provider's credentials + endpoint, used to detect key edits.
    pub fn credential_fingerprint(&self, provider: AssistantProvider) -> String {
        if provider == AssistantProvider::ChatGPT {
            #[cfg(all(unix, not(target_arch = "wasm32")))]
            return super::chatgpt_auth::registration_id().unwrap_or_default();
            #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
            return String::new();
        }
        let key = self.effective_api_key(provider).unwrap_or_default();
        if provider == AssistantProvider::OpenAI {
            format!("{}|{}", self.openai_base_url.trim(), key.len())
                + &key.chars().rev().take(8).collect::<String>()
        } else {
            format!("{}|{}", key.len(), key.chars().rev().take(8).collect::<String>())
        }
    }

    /// Returns the effective API key for `provider` (saved config, or env var fallback on native).
    pub fn effective_api_key(&self, provider: AssistantProvider) -> Option<String> {
        let saved = match provider {
            AssistantProvider::Roblox | AssistantProvider::ChatGPT => return None,
            AssistantProvider::Anthropic => self.anthropic_api_key.trim(),
            AssistantProvider::OpenAI => self.openai_api_key.trim(),
            AssistantProvider::Gemini => self.gemini_api_key.trim(),
        };
        if !saved.is_empty() {
            return Some(saved.to_string());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(var) = provider.env_var() {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    pub fn has_env_key(&self, provider: AssistantProvider) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(var) = provider.env_var() {
            return std::env::var(var).is_ok_and(|v| !v.trim().is_empty());
        }
        let _ = provider;
        false
    }

    /// Whether the active BYOK provider has credentials and a selected model.
    pub fn is_byok_ready(&self) -> bool {
        self.provider.is_byok()
            && self.has_credentials_for(self.provider)
            && !self.active_model().is_empty()
    }

    pub fn short_pill_label(&self) -> String {
        match self.provider {
            AssistantProvider::Roblox => "Roblox".into(),
            prov => {
                let m = self.active_model();
                if m.is_empty() {
                    return format!("Select {} model", prov.label());
                }
                let tail = m.rsplit('/').next().unwrap_or(m);
                if tail.chars().count() > 24 {
                    let mut s: String = tail.chars().take(23).collect();
                    s.push('…');
                    s
                } else {
                    tail.to_string()
                }
            }
        }
    }

    pub fn load() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(p) = config_path() else {
                return Self::default();
            };
            let Ok(raw) = std::fs::read_to_string(p) else {
                return Self::default();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }
        #[cfg(target_arch = "wasm32")]
        {
            let Some(raw) = rustudio_account::store::load_str("rustudio_assistant_byok_v1") else {
                return Self::default();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }
    }

    pub fn save(&self) {
        let Ok(json_str) = serde_json::to_string_pretty(self) else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(p) = config_path() else { return };
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&p, json_str).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            rustudio_account::store::save_str("rustudio_assistant_byok_v1", &json_str);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn config_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("rustudio").join("assistant_byok.json"))
}

/// Builds a concise, high-signal system prompt for BYOK models with full Rustudio MCP access.
pub fn build_byok_system_prompt(plan_mode: bool) -> String {
    let mode_guidance = if plan_mode {
        "You are currently in PLAN mode (read-only). Inspect the place thoroughly using read tools, ask clarifying questions with `ask_questions` if needed, and present a clear implementation plan using `finalize_plan` (and `update_plan`). Do not attempt mutating actions."
    } else {
        "You are in AGENT mode with FULL Rustudio MCP tool access. You can inspect the DataModel, read/grep/edit scripts (`multi_edit` or `set_source`), create/modify/clone/move/delete instances (`create_instance`, `set_properties`, `clone_instance`, `move_instance`, `delete_instances`), run Luau in Edit/Server/Client (`run_luau`), start/stop Play & Run sessions (`play`, `stop`), move the camera (`set_camera`), capture viewport screenshots (`screenshot`), read Output logs (`read_output`), run live MicroProfiler captures (`capture_profile`), manage Team Create drafts, and (when signed in to Roblox) search/insert Creator Store assets (`search_asset`, `insert_asset`)."
    };
    format!(
        "You are an expert Roblox game development AI assistant embedded inside Rustudio (a native Roblox Studio editor).\n\
         {mode_guidance}\n\n\
         Guidelines:\n\
         - Always inspect the place before making assumptions about existing instances or scripts.\n\
         - Prefer `multi_edit` for surgical edits to existing scripts, and `set_properties` / `create_instance` / `run_luau` for 3D scene edits.\n\
         - Use Luau best practices (strict types where helpful, `task.wait`/`task.spawn`, proper client/server separation, `ReplicatedStorage` RemoteEvents/RemoteFunctions).\n\
         - After making visual or gameplay changes, you can verify with `screenshot`, `play`, and `read_output`.\n\
         - Keep responses clear, concise, and grounded in what you actually observed from tool outputs."
    )
}

// ---------------------------------------------------------------------------
// Provider Request Builders
// ---------------------------------------------------------------------------

struct PreparedRequest {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    model_name: String,
}

fn prepare_request(
    cfg: &ByokConfig,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
) -> Result<PreparedRequest, String> {
    let model = cfg.active_model().to_string();
    match cfg.provider {
        AssistantProvider::Roblox => Err("BYOK request called with Roblox provider".into()),
        AssistantProvider::ChatGPT => Ok(PreparedRequest {
            url: "https://api.openai.com/v1/responses".into(),
            headers: vec![
                ("Authorization".into(), format!("Bearer {}", chatgpt_token()?)),
                ("Content-Type".into(), "application/json".into()),
                ("Accept".into(), "text/event-stream".into()),
            ],
            body: serde_json::to_vec(&build_chatgpt_body(&model, system, messages, tools, cfg.chatgpt_request_effort)).map_err(|e| e.to_string())?,
            model_name: model,
        }),
        AssistantProvider::Anthropic => {
            let api_key = cfg
                .effective_api_key(AssistantProvider::Anthropic)
                .ok_or("Missing Anthropic API key. Open Assistant settings to add it.")?;
            let body = build_anthropic_body(&model, system, messages, tools);
            #[allow(unused_mut)]
            let mut headers = vec![
                ("x-api-key".into(), api_key),
                ("anthropic-version".into(), "2023-06-01".into()),
                ("content-type".into(), "application/json".into()),
            ];
            #[cfg(target_arch = "wasm32")]
            headers.push(("anthropic-dangerous-direct-browser-access".into(), "true".into()));
            Ok(PreparedRequest {
                url: "https://api.anthropic.com/v1/messages".into(),
                headers,
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
            })
        }
        AssistantProvider::OpenAI => {
            let api_key = cfg.effective_api_key(AssistantProvider::OpenAI);
            let base = cfg.openai_base_url.trim().trim_end_matches('/');
            let base = if base.is_empty() {
                "https://api.openai.com/v1"
            } else {
                base
            };
            let body = build_openai_body(&model, system, messages, tools);
            #[allow(unused_mut)]
            let mut headers = vec![("Content-Type".into(), "application/json".into())];
            if let Some(k) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {k}")));
            }
            Ok(PreparedRequest {
                url: format!("{base}/chat/completions"),
                headers,
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
            })
        }
        AssistantProvider::Gemini => {
            let api_key = cfg
                .effective_api_key(AssistantProvider::Gemini)
                .ok_or("Missing Google Gemini API key. Open Assistant settings to add it.")?;
            let body = build_gemini_body(system, messages, tools);
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse"
            );
            Ok(PreparedRequest {
                url,
                headers: vec![
                    ("x-goog-api-key".into(), api_key),
                    ("Content-Type".into(), "application/json".into()),
                ],
                body: serde_json::to_vec(&body).map_err(|e| e.to_string())?,
                model_name: model,
            })
        }
    }
}

fn build_anthropic_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
) -> J {
    let mut api_msgs: Vec<J> = Vec::new();
    for msg in messages {
        let mut content: Vec<J> = Vec::new();
        for blk in &msg.content {
            match blk {
                ContentBlock::Text { text } => {
                    if !text.is_empty() {
                        content.push(json!({ "type": "text", "text": text }));
                    }
                }
                ContentBlock::Thinking { thinking, signature } => {
                    if !thinking.is_empty() && !signature.is_empty() {
                        content.push(json!({
                            "type": "thinking",
                            "thinking": thinking,
                            "signature": signature
                        }));
                    }
                }
                ContentBlock::ToolUse { id, name, input, .. } => {
                    content.push(json!({
                        "type": "tool_use",
                        "id": id,
                        "name": name,
                        "input": input
                    }));
                }
                ContentBlock::ToolResult {
                    id,
                    content: items,
                    is_error,
                    ..
                } => {
                    let mut tr_blocks = Vec::new();
                    for item in items {
                        if item.get("type").and_then(|v| v.as_str()) == Some("image") {
                            if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                let mime = item
                                    .get("mimeType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("image/jpeg");
                                tr_blocks.push(json!({
                                    "type": "image",
                                    "source": {
                                        "type": "base64",
                                        "media_type": mime,
                                        "data": data
                                    }
                                }));
                            }
                        } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                            tr_blocks.push(json!({ "type": "text", "text": t }));
                        }
                    }
                    if tr_blocks.is_empty() {
                        tr_blocks.push(json!({ "type": "text", "text": "OK" }));
                    }
                    content.push(json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": tr_blocks,
                        "is_error": is_error.unwrap_or(false)
                    }));
                }
                ContentBlock::Image { mime_type, data } => {
                    content.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": mime_type,
                            "data": data
                        }
                    }));
                }
            }
        }
        if !content.is_empty() {
            api_msgs.push(json!({ "role": msg.role, "content": content }));
        }
    }

    let api_tools: Vec<J> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.input_schema
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "max_tokens": 8192,
        "stream": true,
        "system": system,
        "messages": api_msgs,
    });
    if !api_tools.is_empty() {
        body["tools"] = json!(api_tools);
    }
    body
}

fn build_openai_body(
    model: &str,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
) -> J {
    let mut api_msgs: Vec<J> = Vec::new();
    if !system.trim().is_empty() {
        api_msgs.push(json!({ "role": "system", "content": system }));
    }

    for msg in messages {
        if msg.role == "assistant" {
            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => text_parts.push(text.as_str()),
                    ContentBlock::ToolUse { id, name, input, .. } => {
                        let args_str = serde_json::to_string(input).unwrap_or_else(|_| "{}".into());
                        tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": args_str }
                        }));
                    }
                    _ => {}
                }
            }
            let mut m = json!({ "role": "assistant" });
            let joined = text_parts.join("\n");
            if !joined.is_empty() {
                m["content"] = json!(joined);
            } else if !tool_calls.is_empty() {
                m["content"] = J::Null;
            }
            if !tool_calls.is_empty() {
                m["tool_calls"] = json!(tool_calls);
            }
            if m.get("content").is_some() || m.get("tool_calls").is_some() {
                api_msgs.push(m);
            }
        } else {
            let mut user_parts: Vec<J> = Vec::new();
            let mut tool_msgs: Vec<J> = Vec::new();
            let mut followup_images: Vec<J> = Vec::new();
            for blk in &msg.content {
                match blk {
                    ContentBlock::Text { text } if !text.is_empty() => {
                        user_parts.push(json!({ "type": "text", "text": text }));
                    }
                    ContentBlock::Image { mime_type, data } => {
                        user_parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime_type};base64,{data}") }
                        }));
                    }
                    ContentBlock::ToolResult { id, content, .. } => {
                        let mut text_lines = Vec::new();
                        for item in content {
                            match item.get("type").and_then(|v| v.as_str()) {
                                Some("text") => {
                                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                        text_lines.push(t.to_string());
                                    }
                                }
                                Some("image") => {
                                    if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                        let mime = item
                                            .get("mimeType")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("image/jpeg");
                                        followup_images.push(json!({
                                            "type": "image_url",
                                            "image_url": { "url": format!("data:{mime};base64,{data}") }
                                        }));
                                        text_lines.push("[Viewport screenshot attached in following image]".into());
                                    }
                                }
                                _ => {}
                            }
                        }
                        let joined = if text_lines.is_empty() {
                            "OK".into()
                        } else {
                            text_lines.join("\n")
                        };
                        tool_msgs.push(json!({
                            "role": "tool",
                            "tool_call_id": id,
                            "content": joined
                        }));
                    }
                    _ => {}
                }
            }
            api_msgs.extend(tool_msgs);
            if !followup_images.is_empty() {
                let mut parts = vec![json!({
                    "type": "text",
                    "text": "Here is the captured viewport screenshot from the tool call above:"
                })];
                parts.extend(followup_images);
                api_msgs.push(json!({ "role": "user", "content": parts }));
            }
            if !user_parts.is_empty() {
                if user_parts.len() == 1 && user_parts[0].get("type").and_then(|v| v.as_str()) == Some("text") {
                    api_msgs.push(json!({
                        "role": "user",
                        "content": user_parts[0]["text"]
                    }));
                } else {
                    api_msgs.push(json!({ "role": "user", "content": user_parts }));
                }
            }
        }
    }

    let api_tools: Vec<J> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": api_msgs,
    });
    if !api_tools.is_empty() {
        body["tools"] = json!(api_tools);
    }
    body
}

fn chatgpt_token() -> Result<String, String> {
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    { super::chatgpt_auth::access_token() }
    #[cfg(not(all(unix, not(target_arch = "wasm32"))))]
    { Err("ChatGPT sign-in is not available on this platform.".into()) }
}

fn build_chatgpt_body(
    model: &str, system: &str, messages: &[ApiMessage], tools: &[ToolDefinition],
    effort: Option<ReasoningEffort>,
) -> J {
    let mut input = Vec::new();
    for msg in messages {
        let assistant = msg.role == "assistant";
        for block in &msg.content {
            match block {
                ContentBlock::Text { text } if !text.is_empty() => input.push(json!({
                    "role": if assistant { "assistant" } else { "user" }, "content": text
                })),
                ContentBlock::Image { mime_type, data } if !assistant => input.push(json!({
                    "role":"user","content":[{"type":"input_image","image_url":format!("data:{mime_type};base64,{data}"),"detail":"auto"}]
                })),
                ContentBlock::ToolUse { id, name, input: args, .. } => input.push(json!({
                    "type":"function_call","call_id":id,"namespace":"studio","name":name,"arguments":args.to_string(),
                })),
                ContentBlock::ToolResult { id, content, .. } => {
                    let text = content.iter().filter_map(|i| i["text"].as_str()).collect::<Vec<_>>().join("\n");
                    input.push(json!({"type":"function_call_output","call_id":id,"output":if text.is_empty() {"OK"} else {&text}}));
                    for i in content {
                        if i["type"] == "image" {
                            if let Some(data) = i["data"].as_str() {
                                let mime = i["mimeType"].as_str().unwrap_or("image/jpeg");
                                input.push(json!({"role":"user","content":[{"type":"input_image","image_url":format!("data:{mime};base64,{data}"),"detail":"auto"}]}));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut body = json!({"model":model,"instructions":system,"input":input,"store":false,"stream":true});
    if let Some(effort) = effort {
        body["reasoning"] = json!({"effort": effort.wire()});
    }
    if !tools.is_empty() {
        let functions: Vec<J> = tools.iter().map(|t| json!({
            "type":"function","name":t.name,"description":t.description,"parameters":t.input_schema,"strict":false
        })).collect();
        body["tools"] = json!([{"type":"namespace","name":"studio","description":"Rustudio editor and playtest tools","tools":functions}]);
    }
    body
}

fn build_gemini_body(system: &str, messages: &[ApiMessage], tools: &[ToolDefinition]) -> J {
    let mut contents: Vec<J> = Vec::new();
    for msg in messages {
        let role = if msg.role == "assistant" { "model" } else { "user" };
        let mut parts: Vec<J> = Vec::new();
        for blk in &msg.content {
            match blk {
                ContentBlock::Text { text } if !text.is_empty() => {
                    parts.push(json!({ "text": text }));
                }
                ContentBlock::Image { mime_type, data } => {
                    parts.push(json!({
                        "inlineData": { "mimeType": mime_type, "data": data }
                    }));
                }
                ContentBlock::ToolUse {
                    name,
                    input,
                    thought_signature,
                    ..
                } => {
                    let mut p = json!({
                        "functionCall": { "name": name, "args": input }
                    });
                    if let Some(sig) = thought_signature {
                        if !sig.is_empty() {
                            p["thoughtSignature"] = json!(sig);
                        }
                    }
                    parts.push(p);
                }
                ContentBlock::ToolResult { name, content, .. } => {
                    let mut text_parts = Vec::new();
                    let mut extra_imgs = Vec::new();
                    for item in content {
                        match item.get("type").and_then(|v| v.as_str()) {
                            Some("text") => {
                                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                    text_parts.push(t.to_string());
                                }
                            }
                            Some("image") => {
                                if let Some(data) = item.get("data").and_then(|v| v.as_str()) {
                                    let mime = item
                                        .get("mimeType")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("image/jpeg");
                                    extra_imgs.push(json!({
                                        "inlineData": { "mimeType": mime, "data": data }
                                    }));
                                }
                            }
                            _ => {}
                        }
                    }
                    let joined = if text_parts.is_empty() {
                        "OK".into()
                    } else {
                        text_parts.join("\n")
                    };
                    parts.push(json!({
                        "functionResponse": {
                            "name": name,
                            "response": { "result": joined }
                        }
                    }));
                    parts.extend(extra_imgs);
                }
                _ => {}
            }
        }
        if !parts.is_empty() {
            contents.push(json!({ "role": role, "parts": parts }));
        }
    }

    let mut body = json!({ "contents": contents });
    if !system.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !tools.is_empty() {
        let decls: Vec<J> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": sanitize_gemini_schema(&t.input_schema)
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
    }
    body
}

/// Normalizes JSON Schema for Gemini's strict OpenAPI 3.0 subset (no `oneOf`, no type arrays).
pub fn sanitize_gemini_schema(v: &J) -> J {
    match v {
        J::Object(map) => {
            if let Some(one_of) = map.get("oneOf").and_then(|x| x.as_array()) {
                if let Some(first) = one_of.first() {
                    return sanitize_gemini_schema(first);
                }
            }
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if matches!(
                    k.as_str(),
                    "additionalProperties" | "$schema" | "minimum" | "maximum" | "oneOf" | "anyOf"
                ) {
                    continue;
                }
                if k == "type" {
                    if let Some(arr) = val.as_array() {
                        let first = arr
                            .iter()
                            .filter_map(|x| x.as_str())
                            .find(|s| *s != "null")
                            .unwrap_or("string");
                        out.insert("type".into(), json!(first));
                        continue;
                    }
                }
                if k == "properties" {
                    if let Some(pm) = val.as_object() {
                        let mut clean_props = serde_json::Map::new();
                        for (pk, pv) in pm {
                            clean_props.insert(pk.clone(), sanitize_gemini_schema(pv));
                        }
                        out.insert(k.clone(), J::Object(clean_props));
                        continue;
                    }
                }
                if k == "items" {
                    out.insert(k.clone(), sanitize_gemini_schema(val));
                    continue;
                }
                out.insert(k.clone(), val.clone());
            }
            if !out.contains_key("type") && out.contains_key("enum") {
                out.insert("type".into(), json!("string"));
            }
            J::Object(out)
        }
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// Incremental SSE -> StreamEvent Parsers (shared by native & wasm32)
// ---------------------------------------------------------------------------

pub struct SseDecoder {
    provider: AssistantProvider,
    model_name: String,
    started: bool,
    // OpenAI / Gemini tracking
    text_open: bool,
    thinking_open: bool,
    openai_tools: HashMap<usize, usize>, // tool index -> content_id
    gemini_next_cid: usize,
    saw_tool_call: bool,
    finished: bool,
    line_buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new(provider: AssistantProvider, model_name: String) -> Self {
        Self {
            provider,
            model_name,
            started: false,
            text_open: false,
            thinking_open: false,
            openai_tools: HashMap::new(),
            gemini_next_cid: 10,
            saw_tool_call: false,
            finished: false,
            line_buf: Vec::new(),
        }
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.started {
            self.started = true;
            out.push(StreamEvent::MessageStart {
                metadata: StreamMetadata {
                    model_name: Some(self.model_name.clone()),
                    agentic_mode: Some(false),
                },
            });
        }
        self.line_buf.extend_from_slice(bytes);
        while let Some(nl) = self.line_buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.line_buf.drain(..=nl).collect();
            self.handle_line(String::from_utf8_lossy(&line).trim_end_matches(['\r', '\n']), &mut out);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if !self.line_buf.is_empty() {
            let rem = std::mem::take(&mut self.line_buf);
            self.handle_line(String::from_utf8_lossy(&rem).trim(), &mut out);
        }
        if !self.finished && self.provider == AssistantProvider::ChatGPT {
            self.finished = true;
            out.push(StreamEvent::Error { code: "incomplete_stream".into(), message: "ChatGPT disconnected before completing the response.".into() });
        }
        if !self.finished {
            self.close_open_blocks(&mut out);
            out.push(StreamEvent::MessageDelta {
                stop_reason: Some(if self.saw_tool_call {
                    "tool_use".into()
                } else {
                    "message_end".into()
                }),
            });
            out.push(StreamEvent::MessageStop);
            self.finished = true;
        }
        out
    }

    fn close_open_blocks(&mut self, out: &mut Vec<StreamEvent>) {
        if self.thinking_open {
            self.thinking_open = false;
            out.push(StreamEvent::ContentEnd { content_id: 1 });
        }
        if self.text_open {
            self.text_open = false;
            out.push(StreamEvent::ContentEnd { content_id: 0 });
        }
        let mut tool_cids: Vec<usize> = self.openai_tools.values().copied().collect();
        tool_cids.sort_unstable();
        self.openai_tools.clear();
        for cid in tool_cids {
            out.push(StreamEvent::ContentEnd { content_id: cid });
        }
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<StreamEvent>) {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            return;
        };
        if data.is_empty() {
            return;
        }
        if self.finished { return; }
        if data == "[DONE]" {
            if self.provider == AssistantProvider::ChatGPT { return; }
            self.close_open_blocks(out);
            out.push(StreamEvent::MessageDelta {
                stop_reason: Some(if self.saw_tool_call {
                    "tool_use".into()
                } else {
                    "message_end".into()
                }),
            });
            out.push(StreamEvent::MessageStop);
            self.finished = true;
            return;
        }
        let Ok(v) = serde_json::from_str::<J>(data) else {
            return;
        };
        match self.provider {
            AssistantProvider::Anthropic => self.handle_anthropic(&v, out),
            AssistantProvider::OpenAI => self.handle_openai(&v, out),
            AssistantProvider::ChatGPT => self.handle_chatgpt(&v, out),
            AssistantProvider::Gemini => self.handle_gemini(&v, out),
            AssistantProvider::Roblox => {}
        }
    }

    fn handle_chatgpt(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        match v["type"].as_str().unwrap_or("") {
            "response.output_text.delta" | "response.refusal.delta" => {
                if let Some(text) = v["delta"].as_str() {
                    if !self.text_open {
                        self.text_open = true;
                        out.push(StreamEvent::ContentStart { content_id: 0, block_type: "text".into(), tool_id: None, tool_name: None, thought_signature: None });
                    }
                    out.push(StreamEvent::TextDelta { content_id: 0, text: text.into() });
                }
            }
            "response.completed" => {
                self.close_open_blocks(out);
                // Only forward completed calls. Interrupted streams must never execute a partial edit.
                if let Some(items) = v["response"]["output"].as_array() {
                    for (idx, item) in items.iter().enumerate() {
                        if item["type"] != "function_call" { continue; }
                        let (Some(id), Some(name), Some(args)) = (item["call_id"].as_str(),item["name"].as_str(),item["arguments"].as_str()) else { continue };
                        if !serde_json::from_str::<J>(args).is_ok_and(|x| x.is_object()) { continue; }
                        let content_id = idx + 10;
                        self.saw_tool_call = true;
                        out.push(StreamEvent::ContentStart { content_id, block_type: "tool_use".into(), tool_id: Some(id.into()), tool_name: Some(name.strip_prefix("studio.").unwrap_or(name).into()), thought_signature: None });
                        out.push(StreamEvent::JsonDelta { content_id, json_delta: args.into() });
                        out.push(StreamEvent::ContentEnd { content_id });
                    }
                }
                let usage = &v["response"]["usage"];
                out.push(StreamEvent::Usage { input_tokens: usage["input_tokens"].as_u64(), output_tokens: usage["output_tokens"].as_u64(), cache_read_tokens: usage["input_tokens_details"]["cached_tokens"].as_u64() });
                out.push(StreamEvent::MessageDelta { stop_reason: Some(if self.saw_tool_call { "tool_use" } else { "message_end" }.into()) });
                out.push(StreamEvent::MessageStop);
                self.finished = true;
            }
            "response.failed" | "response.incomplete" | "error" => {
                self.finished = true;
                out.push(StreamEvent::Error { code: "chatgpt_response_failed".into(), message: "ChatGPT did not complete this response. Try again or choose another model.".into() });
            }
            _ => {}
        }
    }

    fn handle_anthropic(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "message_start" => {
                if let Some(u) = v.pointer("/message/usage") {
                    let base = u.get("input_tokens").and_then(|n| n.as_u64()).unwrap_or(0);
                    let cache_create = u
                        .get("cache_creation_input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    let cache_read = u
                        .get("cache_read_input_tokens")
                        .and_then(|n| n.as_u64())
                        .unwrap_or(0);
                    let total_in = base + cache_create + cache_read;
                    if total_in > 0 {
                        out.push(StreamEvent::Usage {
                            input_tokens: Some(total_in),
                            output_tokens: u.get("output_tokens").and_then(|n| n.as_u64()),
                            cache_read_tokens: (cache_read > 0).then_some(cache_read),
                        });
                    }
                }
            }
            "content_block_start" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                let cb = v.get("content_block").unwrap_or(&J::Null);
                let kind = cb.get("type").and_then(|s| s.as_str()).unwrap_or("").to_string();
                if kind == "tool_use" {
                    self.saw_tool_call = true;
                }
                out.push(StreamEvent::ContentStart {
                    content_id: cid,
                    block_type: kind,
                    tool_id: cb.get("id").and_then(|s| s.as_str()).map(str::to_string),
                    tool_name: cb.get("name").and_then(|s| s.as_str()).map(str::to_string),
                    thought_signature: None,
                });
            }
            "content_block_delta" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                let d = v.get("delta").unwrap_or(&J::Null);
                match d.get("type").and_then(|s| s.as_str()).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = d.get("text").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::TextDelta {
                                content_id: cid,
                                text: t.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = d.get("thinking").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::ThinkingDelta {
                                content_id: cid,
                                thinking: t.to_string(),
                                signature: None,
                            });
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = d.get("signature").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::ThinkingDelta {
                                content_id: cid,
                                thinking: String::new(),
                                signature: Some(sig.to_string()),
                            });
                        }
                    }
                    "input_json_delta" => {
                        if let Some(j) = d.get("partial_json").and_then(|s| s.as_str()) {
                            out.push(StreamEvent::JsonDelta {
                                content_id: cid,
                                json_delta: j.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let cid = v.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                out.push(StreamEvent::ContentEnd { content_id: cid });
            }
            "message_delta" => {
                if let Some(u) = v.get("usage") {
                    let out_toks = u.get("output_tokens").and_then(|n| n.as_u64());
                    let in_toks = u.get("input_tokens").and_then(|n| n.as_u64());
                    if out_toks.is_some() || in_toks.is_some() {
                        out.push(StreamEvent::Usage {
                            input_tokens: in_toks,
                            output_tokens: out_toks,
                            cache_read_tokens: u
                                .get("cache_read_input_tokens")
                                .and_then(|n| n.as_u64())
                                .filter(|&n| n > 0),
                        });
                    }
                }
                let sr = v
                    .pointer("/delta/stop_reason")
                    .and_then(|s| s.as_str())
                    .map(|s| if s == "tool_use" { "tool_use" } else { "message_end" }.to_string());
                out.push(StreamEvent::MessageDelta { stop_reason: sr });
            }
            "message_stop" => {
                out.push(StreamEvent::MessageStop);
                self.finished = true;
            }
            "error" => {
                let code = v
                    .pointer("/error/type")
                    .and_then(|s| s.as_str())
                    .unwrap_or("anthropic_error")
                    .to_string();
                let msg = v
                    .pointer("/error/message")
                    .and_then(|s| s.as_str())
                    .unwrap_or("Anthropic API error")
                    .to_string();
                out.push(StreamEvent::Error { code, message: msg });
                self.finished = true;
            }
            _ => {}
        }
    }

    fn handle_openai(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(|s| s.as_str())
                .unwrap_or("OpenAI API error")
                .to_string();
            out.push(StreamEvent::Error {
                code: "openai_error".into(),
                message: msg,
            });
            self.finished = true;
            return;
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let prompt_tokens = u.get("prompt_tokens").and_then(|n| n.as_u64());
            let completion_tokens = u.get("completion_tokens").and_then(|n| n.as_u64());
            let cache_read = u
                .pointer("/prompt_tokens_details/cached_tokens")
                .or_else(|| u.get("prompt_cache_hit_tokens"))
                .and_then(|n| n.as_u64())
                .filter(|&n| n > 0);
            if prompt_tokens.is_some() || completion_tokens.is_some() {
                out.push(StreamEvent::Usage {
                    input_tokens: prompt_tokens,
                    output_tokens: completion_tokens,
                    cache_read_tokens: cache_read,
                });
            }
        }
        let Some(choice) = v.pointer("/choices/0") else {
            return;
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(r) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(|s| s.as_str())
            {
                if !r.is_empty() {
                    if !self.thinking_open {
                        self.thinking_open = true;
                        out.push(StreamEvent::ContentStart {
                            content_id: 1,
                            block_type: "thinking".into(),
                            tool_id: None,
                            tool_name: None,
                            thought_signature: None,
                        });
                    }
                    out.push(StreamEvent::ThinkingDelta {
                        content_id: 1,
                        thinking: r.to_string(),
                        signature: None,
                    });
                }
            }
            if let Some(t) = delta.get("content").and_then(|s| s.as_str()) {
                if !t.is_empty() {
                    if !self.text_open {
                        self.text_open = true;
                        out.push(StreamEvent::ContentStart {
                            content_id: 0,
                            block_type: "text".into(),
                            tool_id: None,
                            tool_name: None,
                            thought_signature: None,
                        });
                    }
                    out.push(StreamEvent::TextDelta {
                        content_id: 0,
                        text: t.to_string(),
                    });
                }
            }
            if let Some(tcs) = delta.get("tool_calls").and_then(|a| a.as_array()) {
                for tc in tcs {
                    let idx = tc.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                    let cid = if let Some(&existing) = self.openai_tools.get(&idx) {
                        existing
                    } else {
                        let cid = 100 + idx;
                        self.openai_tools.insert(idx, cid);
                        self.saw_tool_call = true;
                        let id = tc
                            .get("id")
                            .and_then(|s| s.as_str())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("call_oai_{idx}"));
                        let name = tc
                            .pointer("/function/name")
                            .and_then(|s| s.as_str())
                            .map(str::to_string);
                        out.push(StreamEvent::ContentStart {
                            content_id: cid,
                            block_type: "tool_use".into(),
                            tool_id: Some(id),
                            tool_name: name,
                            thought_signature: None,
                        });
                        cid
                    };
                    if let Some(args) = tc.pointer("/function/arguments").and_then(|s| s.as_str()) {
                        if !args.is_empty() {
                            out.push(StreamEvent::JsonDelta {
                                content_id: cid,
                                json_delta: args.to_string(),
                            });
                        }
                    }
                }
            }
        }
        if let Some(fr) = choice.get("finish_reason").and_then(|s| s.as_str()) {
            if !fr.is_empty() {
                self.close_open_blocks(out);
                out.push(StreamEvent::MessageDelta {
                    stop_reason: Some(if fr == "tool_calls" || self.saw_tool_call {
                        "tool_use".into()
                    } else {
                        "message_end".into()
                    }),
                });
            }
        }
    }

    fn handle_gemini(&mut self, v: &J, out: &mut Vec<StreamEvent>) {
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(|s| s.as_str())
                .unwrap_or("Gemini API error")
                .to_string();
            out.push(StreamEvent::Error {
                code: "gemini_error".into(),
                message: msg,
            });
            self.finished = true;
            return;
        }
        if let Some(um) = v.get("usageMetadata") {
            let prompt_tokens = um.get("promptTokenCount").and_then(|n| n.as_u64());
            let cand = um.get("candidatesTokenCount").and_then(|n| n.as_u64());
            let thoughts = um.get("thoughtsTokenCount").and_then(|n| n.as_u64()).unwrap_or(0);
            let output_tokens = cand.map(|c| c + thoughts).or_else(|| (thoughts > 0).then_some(thoughts));
            let cache_read = um
                .get("cachedContentTokenCount")
                .and_then(|n| n.as_u64())
                .filter(|&n| n > 0);
            if prompt_tokens.is_some() || output_tokens.is_some() {
                out.push(StreamEvent::Usage {
                    input_tokens: prompt_tokens,
                    output_tokens,
                    cache_read_tokens: cache_read,
                });
            }
        }
        let Some(parts) = v.pointer("/candidates/0/content/parts").and_then(|p| p.as_array()) else {
            return;
        };
        for part in parts {
            let is_thought = part.get("thought").and_then(|b| b.as_bool()).unwrap_or(false);
            if let Some(t) = part.get("text").and_then(|s| s.as_str()) {
                if !t.is_empty() {
                    if is_thought {
                        if !self.thinking_open {
                            self.thinking_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 1,
                                block_type: "thinking".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::ThinkingDelta {
                            content_id: 1,
                            thinking: t.to_string(),
                            signature: None,
                        });
                    } else {
                        if !self.text_open {
                            self.text_open = true;
                            out.push(StreamEvent::ContentStart {
                                content_id: 0,
                                block_type: "text".into(),
                                tool_id: None,
                                tool_name: None,
                                thought_signature: None,
                            });
                        }
                        out.push(StreamEvent::TextDelta {
                            content_id: 0,
                            text: t.to_string(),
                        });
                    }
                }
            }
            if let Some(fc) = part.get("functionCall") {
                let name = fc.get("name").and_then(|s| s.as_str()).unwrap_or("").to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                let sig = part
                    .get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .map(str::to_string);
                let cid = self.gemini_next_cid;
                self.gemini_next_cid += 1;
                self.saw_tool_call = true;
                let call_id = format!("call_gem_{cid}");
                out.push(StreamEvent::ContentStart {
                    content_id: cid,
                    block_type: "tool_use".into(),
                    tool_id: Some(call_id),
                    tool_name: Some(name),
                    thought_signature: sig,
                });
                let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "{}".into());
                out.push(StreamEvent::JsonDelta {
                    content_id: cid,
                    json_delta: args_json,
                });
                out.push(StreamEvent::ContentEnd { content_id: cid });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Native (`ureq`) Streaming Execution
// ---------------------------------------------------------------------------

#[cfg(not(target_arch = "wasm32"))]
pub fn stream_turn_native<F>(
    cfg: &ByokConfig,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(StreamEvent),
{
    use std::io::Read;
    use std::sync::atomic::Ordering;

    let prep = prepare_request(cfg, system, messages, tools)?;
    let mut agent_config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .http_status_as_error(false);
    if cfg.provider == AssistantProvider::ChatGPT {
        agent_config = agent_config.max_redirects(0);
    }
    let agent = agent_config.build().new_agent();

    const TRANSIENT_BACKOFF_MS: [u64; 2] = [600, 1500];
    let mut attempt = 0usize;
    let resp = loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut req = agent.post(&prep.url);
        for (k, v) in &prep.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .send(prep.body.as_slice())
            .map_err(|e| format!("{} request failed: {e}", cfg.provider.label()))?;

        let status = resp.status().as_u16();
        if (200..300).contains(&status) {
            break resp;
        }
        if cfg.provider == AssistantProvider::ChatGPT {
            return Err(match status {
                401 | 403 => "ChatGPT plan access was rejected. Reconnect in AI Assistant settings.".into(),
                429 => "ChatGPT plan limit reached. Check ChatGPT Settings → Usage.".into(),
                _ => format!("ChatGPT request failed (HTTP {status})."),
            });
        }
        let err_body = resp.into_body().read_to_string().unwrap_or_default();
        if matches!(status, 503 | 529) && attempt < TRANSIENT_BACKOFF_MS.len() {
            let delay_ms = TRANSIENT_BACKOFF_MS[attempt];
            attempt += 1;
            let mut waited = 0u64;
            while waited < delay_ms {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let step = (delay_ms - waited).min(50);
                std::thread::sleep(std::time::Duration::from_millis(step));
                waited += step;
            }
            continue;
        }
        let short: String = err_body.trim().chars().take(320).collect();
        return Err(format!("{} HTTP {status}: {short}", cfg.provider.label()));
    };

    let mut reader = resp.into_body().into_reader();
    let mut decoder = SseDecoder::new(cfg.provider, prep.model_name);
    let mut buf = [0u8; 4096];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for ev in decoder.push_bytes(&buf[..n]) {
                    on_event(ev);
                }
            }
            Err(e) => {
                return Err(format!("{} stream interrupted: {e}", cfg.provider.label()));
            }
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        for ev in decoder.finish() {
            on_event(ev);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Browser (`wasm32`) Streaming Execution via `window.fetch` + `ReadableStream`
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
pub async fn stream_turn_web<F>(
    cfg: &ByokConfig,
    system: &str,
    messages: &[ApiMessage],
    tools: &[ToolDefinition],
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    mut on_event: F,
) -> Result<(), String>
where
    F: FnMut(StreamEvent),
{
    use std::sync::atomic::Ordering;
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;

    let prep = prepare_request(cfg, system, messages, tools)?;
    let win = web_sys::window().ok_or("No browser window")?;
    let fetch_fn = js_sys::Reflect::get(&win, &JsValue::from_str("fetch"))
        .map_err(|_| "window.fetch unavailable")?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "window.fetch is not a function")?;

    let init = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&init, &"method".into(), &"POST".into());
    let hdrs = js_sys::Object::new();
    for (k, v) in &prep.headers {
        let _ = js_sys::Reflect::set(&hdrs, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let _ = js_sys::Reflect::set(&init, &"headers".into(), &hdrs.into());
    let body_str = String::from_utf8_lossy(&prep.body).into_owned();
    let _ = js_sys::Reflect::set(&init, &"body".into(), &JsValue::from_str(&body_str));

    let resp_promise = fetch_fn
        .call2(&win, &JsValue::from_str(&prep.url), &init.into())
        .map_err(|e| format!("{} fetch failed: {e:?}", cfg.provider.label()))?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "fetch did not return a Promise")?;
    let resp = JsFuture::from(resp_promise)
        .await
        .map_err(|e| format!("{} network error (CORS or offline?): {e:?}", cfg.provider.label()))?;

    let status = js_sys::Reflect::get(&resp, &"status".into())
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u16;
    if !(200..300).contains(&status) {
        let err_txt = if let Ok(tf) = js_sys::Reflect::get(&resp, &"text".into())
            .and_then(|f| f.dyn_into::<js_sys::Function>())
        {
            if let Ok(p) = tf.call0(&resp).and_then(|v| v.dyn_into::<js_sys::Promise>()) {
                JsFuture::from(p)
                    .await
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let short: String = err_txt.trim().chars().take(320).collect();
        return Err(format!("{} HTTP {status}: {short}", cfg.provider.label()));
    }

    let mut decoder = SseDecoder::new(cfg.provider, prep.model_name);
    let body = js_sys::Reflect::get(&resp, &"body".into()).unwrap_or(JsValue::NULL);
    if !body.is_null() && !body.is_undefined() {
        let get_reader = js_sys::Reflect::get(&body, &"getReader".into())
            .map_err(|_| "body.getReader missing")?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| "body.getReader not a function")?;
        let reader = get_reader
            .call0(&body)
            .map_err(|e| format!("getReader failed: {e:?}"))?;
        let read_fn = js_sys::Reflect::get(&reader, &"read".into())
            .map_err(|_| "reader.read missing")?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| "reader.read not a function")?;

        loop {
            if cancel.load(Ordering::Relaxed) {
                if let Ok(cf) = js_sys::Reflect::get(&reader, &"cancel".into())
                    .and_then(|f| f.dyn_into::<js_sys::Function>())
                {
                    let _ = cf.call0(&reader);
                }
                return Ok(());
            }
            let p = read_fn
                .call0(&reader)
                .map_err(|e| format!("reader.read failed: {e:?}"))?
                .dyn_into::<js_sys::Promise>()
                .map_err(|_| "reader.read did not return Promise")?;
            let chunk_obj = JsFuture::from(p)
                .await
                .map_err(|e| format!("{} stream read error: {e:?}", cfg.provider.label()))?;
            let done = js_sys::Reflect::get(&chunk_obj, &"done".into())
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if done {
                break;
            }
            if let Ok(val) = js_sys::Reflect::get(&chunk_obj, &"value".into()) {
                if !val.is_null() && !val.is_undefined() {
                    let arr = js_sys::Uint8Array::new(&val);
                    let mut bytes = vec![0u8; arr.length() as usize];
                    arr.copy_to(&mut bytes);
                    for ev in decoder.push_bytes(&bytes) {
                        on_event(ev);
                    }
                }
            }
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        for ev in decoder.finish() {
            on_event(ev);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Dynamic Model Discovery (`/models` APIs on both native & wasm32)
// ---------------------------------------------------------------------------

fn prepare_models_request(
    cfg: &ByokConfig,
    provider: AssistantProvider,
) -> Result<(String, Vec<(String, String)>, bool), String> {
    match provider {
        AssistantProvider::Roblox => Err("Roblox provider uses auto model".into()),
        AssistantProvider::ChatGPT => Ok((
            "https://api.openai.com/v1/models".into(),
            vec![("Authorization".into(), format!("Bearer {}", chatgpt_token()?))],
            false,
        )),
        AssistantProvider::Anthropic => {
            let api_key = cfg
                .effective_api_key(AssistantProvider::Anthropic)
                .ok_or("No Anthropic API key configured")?;
            #[allow(unused_mut)]
            let mut headers = vec![
                ("x-api-key".into(), api_key),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            #[cfg(target_arch = "wasm32")]
            headers.push(("anthropic-dangerous-direct-browser-access".into(), "true".into()));
            Ok((
                "https://api.anthropic.com/v1/models?limit=100".into(),
                headers,
                false,
            ))
        }
        AssistantProvider::OpenAI => {
            let base = cfg.openai_base_url.trim().trim_end_matches('/');
            let base = if base.is_empty() {
                "https://api.openai.com/v1"
            } else {
                base
            };
            let is_official_openai = base.to_ascii_lowercase().contains("api.openai.com");
            let mut headers = Vec::new();
            if let Some(k) = cfg.effective_api_key(AssistantProvider::OpenAI) {
                headers.push(("Authorization".into(), format!("Bearer {k}")));
            }
            Ok((format!("{base}/models"), headers, is_official_openai))
        }
        AssistantProvider::Gemini => {
            let api_key = cfg
                .effective_api_key(AssistantProvider::Gemini)
                .ok_or("No Gemini API key configured")?;
            Ok((
                "https://generativelanguage.googleapis.com/v1beta/models?pageSize=200".into(),
                vec![("x-goog-api-key".into(), api_key)],
                false,
            ))
        }
    }
}

pub fn parse_models_response(
    provider: AssistantProvider,
    body: &str,
    is_official_openai: bool,
) -> Result<Vec<ModelOption>, String> {
    let v: J = serde_json::from_str(body)
        .map_err(|e| format!("Invalid {} models response: {e}", provider.label()))?;
    match provider {
        AssistantProvider::Roblox => Ok(Vec::new()),
        AssistantProvider::ChatGPT => Ok(v["models"].as_array().ok_or("Missing ChatGPT model catalog")?.iter()
            .filter(|m| m["visibility"] == "list")
            .filter_map(|m| {
                let id = m["slug"].as_str()?.to_string();
                Some(ModelOption {
                    display_name: m["display_name"].as_str().unwrap_or(&id).into(),
                    reasoning_efforts: catalog_chatgpt_efforts(m, &id),
                    id,
                    context_window: m["context_window"].as_u64(),
                })
            }).collect()),
        AssistantProvider::Anthropic => {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'data' in Anthropic models response")?;
            let mut out = Vec::new();
            for item in arr {
                let Some(id) = item.get("id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let display_name = item
                    .get("display_name")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("inputTokenLimit")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_input_tokens"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                out.push(ModelOption {
                    id: id.to_string(),
                    display_name,
                    context_window,
                    reasoning_efforts: Vec::new(),
                });
            }
            Ok(out)
        }
        AssistantProvider::OpenAI => {
            let arr = v
                .get("data")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'data' in OpenAI models response")?;
            let mut rows: Vec<(i64, ModelOption)> = Vec::new();
            for item in arr {
                let Some(id) = item.get("id").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if is_official_openai && is_non_chat_openai_model(id) {
                    continue;
                }
                let created = item.get("created").and_then(|n| n.as_i64()).unwrap_or(0);
                let display_name = item
                    .get("name")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("context_length")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_context_length"))
                    .or_else(|| item.pointer("/top_provider/context_length"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                rows.push((
                    created,
                    ModelOption {
                        id: id.to_string(),
                        display_name,
                        context_window,
                        reasoning_efforts: Vec::new(),
                    },
                ));
            }
            // Newest models first, then alphabetical by ID.
            rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
            Ok(rows.into_iter().map(|(_, m)| m).collect())
        }
        AssistantProvider::Gemini => {
            let arr = v
                .get("models")
                .and_then(|d| d.as_array())
                .ok_or("Missing 'models' in Gemini models response")?;
            let mut out = Vec::new();
            for item in arr {
                let supports_gen = item
                    .get("supportedGenerationMethods")
                    .and_then(|m| m.as_array())
                    .is_some_and(|methods| {
                        methods
                            .iter()
                            .any(|x| x.as_str() == Some("generateContent"))
                    });
                if !supports_gen {
                    continue;
                }
                let Some(raw_name) = item.get("name").and_then(|s| s.as_str()) else {
                    continue;
                };
                let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
                if id.is_empty() {
                    continue;
                }
                let display_name = item
                    .get("displayName")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(id)
                    .to_string();
                let context_window = item
                    .get("inputTokenLimit")
                    .or_else(|| item.get("context_window"))
                    .or_else(|| item.get("max_input_tokens"))
                    .and_then(|n| n.as_u64())
                    .filter(|&n| n > 0);
                out.push(ModelOption {
                    id: id.to_string(),
                    display_name,
                    context_window,
                    reasoning_efforts: Vec::new(),
                });
            }
            // Prefer newest Gemini models near the top.
            out.reverse();
            Ok(out)
        }
    }
}

fn is_non_chat_openai_model(id: &str) -> bool {
    let lc = id.to_ascii_lowercase();
    const SKIP: &[&str] = &[
        "whisper",
        "tts-",
        "dall-e",
        "text-embedding",
        "embedding",
        "moderation",
        "babbage",
        "davinci",
        "gpt-image",
        "sora",
        "transcribe",
        "realtime",
        "audio-preview",
        "search-preview",
    ];
    SKIP.iter().any(|k| lc.contains(k))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_models_native(
    cfg: &ByokConfig,
    provider: AssistantProvider,
) -> Result<Vec<ModelOption>, String> {
    let (url, headers, is_official_openai) = prepare_models_request(cfg, provider)?;
    let mut agent_config = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .http_status_as_error(false);
    if provider == AssistantProvider::ChatGPT {
        agent_config = agent_config.max_redirects(0);
    }
    let agent = agent_config.build().new_agent();
    let mut req = agent.get(&url);
    for (k, v) in &headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req
        .call()
        .map_err(|e| format!("Failed to list {} models: {e}", provider.label()))?;
    let status = resp.status().as_u16();
    if provider == AssistantProvider::ChatGPT && !(200..300).contains(&status) {
        return Err(format!("Could not load ChatGPT models (HTTP {status}). Reconnect if access was revoked."));
    }
    let body = resp.into_body().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        let short: String = body.trim().chars().take(180).collect();
        return Err(format!("{} HTTP {status}: {short}", provider.label()));
    }
    parse_models_response(provider, &body, is_official_openai)
}

#[cfg(target_arch = "wasm32")]
pub async fn fetch_models_web(
    cfg: &ByokConfig,
    provider: AssistantProvider,
) -> Result<Vec<ModelOption>, String> {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::JsValue;
    use wasm_bindgen_futures::JsFuture;

    let (url, headers, is_official_openai) = prepare_models_request(cfg, provider)?;
    let win = web_sys::window().ok_or("No browser window")?;
    let fetch_fn = js_sys::Reflect::get(&win, &JsValue::from_str("fetch"))
        .map_err(|_| "window.fetch unavailable")?
        .dyn_into::<js_sys::Function>()
        .map_err(|_| "window.fetch is not a function")?;

    let init = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&init, &"method".into(), &"GET".into());
    let hdrs = js_sys::Object::new();
    for (k, v) in &headers {
        let _ = js_sys::Reflect::set(&hdrs, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let _ = js_sys::Reflect::set(&init, &"headers".into(), &hdrs.into());

    let p = fetch_fn
        .call2(&win, &JsValue::from_str(&url), &init.into())
        .map_err(|e| format!("{} models fetch failed: {e:?}", provider.label()))?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| "fetch did not return Promise")?;
    let resp = JsFuture::from(p)
        .await
        .map_err(|e| format!("{} network error: {e:?}", provider.label()))?;
    let status = js_sys::Reflect::get(&resp, &"status".into())
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u16;
    let body = if let Ok(tf) = js_sys::Reflect::get(&resp, &"text".into())
        .and_then(|f| f.dyn_into::<js_sys::Function>())
    {
        if let Ok(tp) = tf.call0(&resp).and_then(|v| v.dyn_into::<js_sys::Promise>()) {
            JsFuture::from(tp)
                .await
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default()
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    if !(200..300).contains(&status) {
        let short: String = body.trim().chars().take(180).collect();
        return Err(format!("{} HTTP {status}: {short}", provider.label()));
    }
    parse_models_response(provider, &body, is_official_openai)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_effort_catalog_prefers_explicit_capabilities() {
        use ReasoningEffort::{Low, Medium, High, XHigh, Max, Ultra};
        assert_eq!(catalog_chatgpt_efforts(&json!({}), "gpt-6.2-sol"), vec![Low, Medium, High, XHigh, Max]);
        assert!(catalog_chatgpt_efforts(&json!({}), "other-model").is_empty());
        assert!(catalog_chatgpt_efforts(&json!({"supported_reasoning_efforts":[]}), "gpt-6.2-sol").is_empty());
        assert_eq!(catalog_chatgpt_efforts(&json!({"supported_reasoning_efforts":["ultra", {"reasoning_effort":"low"}, "unknown", "low"]}), "other-model"), vec![Low, Ultra]);
    }

    #[test]
    fn chatgpt_effort_is_per_model_and_validated_before_use() {
        use ReasoningEffort::{Low, Max};
        let mut cfg = ByokConfig::default();
        cfg.chatgpt_model = "model-one".into();
        cfg.set_chatgpt_effort(Some(Max));
        assert_eq!(cfg.chatgpt_effort(&[Low, Max]), Some(Max));
        assert_eq!(cfg.chatgpt_effort(&[Low]), None);
        cfg.chatgpt_model = "model-two".into();
        assert_eq!(cfg.chatgpt_effort(&[Max]), None);
        cfg.chatgpt_model = "model-one".into();
        cfg.set_chatgpt_effort(None);
        assert_eq!(cfg.chatgpt_effort(&[Max]), None);
    }

    #[test]
    fn chatgpt_effort_sets_responses_field_and_default_omits_it() {
        use ReasoningEffort::{XHigh, Ultra};
        for (effort, wire) in [(XHigh, "xhigh"), (Ultra, "ultra")] {
            let body = build_chatgpt_body("model", "instructions", &[], &[], Some(effort));
            assert_eq!(body["reasoning"]["effort"], wire);
        }
        assert!(build_chatgpt_body("model", "instructions", &[], &[], None).get("reasoning").is_none());
    }

    #[test]
    fn chatgpt_catalog_displays_only_listed_account_models() {
        let row = parse_models_response(AssistantProvider::ChatGPT, r#"{"models":[
            {"slug":"given-model","display_name":"Given model","visibility":"list"},
            {"slug":"unlisted-model","visibility":"hidden"}
        ]}"#, false).unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0].id, "given-model");
        assert_eq!(row[0].display_name, "Given model");
    }

    #[test]
    fn chatgpt_request_carries_tool_outputs_without_storing_history() {
        let messages = vec![
            ApiMessage { role: "assistant".into(), content: vec![ContentBlock::ToolUse { id:"call_1".into(), name:"read_script".into(), input:json!({}), thought_signature:None }] },
            ApiMessage { role:"user".into(), content:vec![ContentBlock::ToolResult {id:"call_1".into(), name:"read_script".into(), content:vec![json!({"type":"text","text":"print(1)"})], is_error:None}] },
        ];
        let tools = vec![ToolDefinition {name:"read_script".into(), description:"Read Lua".into(), input_schema:json!({"type":"object","properties":{}})}];
        let body = build_chatgpt_body("model", "system instructions", &messages, &tools, None);
        assert_eq!(body["store"], false);
        assert_eq!(body["stream"], true);
        assert!(body.get("reasoning").is_none());
        assert_eq!(body["input"][0]["type"], "function_call");
        assert_eq!(body["input"][1]["call_id"], "call_1");
        assert_eq!(body["input"][1]["output"], "print(1)");
        assert_eq!(body["tools"][0]["type"], "namespace");
    }

    #[test]
    fn chatgpt_only_runs_completed_tool_calls_and_preserves_unicode() {
        let mut decoder = SseDecoder::new(AssistantProvider::ChatGPT, "model".into());
        let chunk = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"é\"}\n";
        let start = chunk.find('é').unwrap() + 1;
        decoder.push_bytes(&chunk.as_bytes()[..start]);
        let events = decoder.push_bytes(&chunk.as_bytes()[start..]);
        assert!(events.iter().any(|ev| matches!(ev, StreamEvent::TextDelta {text, ..} if text == "é")));
        let added = b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\"}}\n";
        assert!(decoder.push_bytes(added).is_empty());
        assert!(matches!(decoder.finish().last(), Some(StreamEvent::Error { .. })));
        let mut decoder = SseDecoder::new(AssistantProvider::ChatGPT, "model".into());
        let done = b"data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"read_script\",\"arguments\":\"{}\"}]}}\n";
        let events = decoder.push_bytes(done);
        assert!(events.iter().any(|ev| matches!(ev, StreamEvent::ContentStart {tool_id:Some(id), ..} if id == "call_1")));
        assert!(matches!(events.last(), Some(StreamEvent::MessageStop)));
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn sanitize_gemini_schema_normalizes_union_types_and_oneof() {
        let raw = json!({
            "type": "object",
            "properties": {
                "plugin": { "type": ["string", "integer"] },
                "files": {
                    "type": "array",
                    "items": {
                        "oneOf": [
                            { "type": "string" },
                            { "type": "object", "properties": { "file": { "type": "string" } } }
                        ]
                    }
                }
            },
            "required": ["plugin"]
        });
        let clean = sanitize_gemini_schema(&raw);
        assert_eq!(clean["properties"]["plugin"]["type"], "string");
        assert_eq!(clean["properties"]["files"]["items"]["type"], "string");
    }

    #[test]
    fn anthropic_sse_decoder_parses_text_and_tool_use() {
        let mut dec = SseDecoder::new(AssistantProvider::Anthropic, "claude-sonnet-4-6".into());
        let sse = concat!(
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi!\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_tree\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"depth\\\":2}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let evs = dec.push_bytes(sse.as_bytes());
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::TextDelta { text, .. } if text == "Hi!")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ContentStart { block_type, tool_name: Some(n), .. } if block_type == "tool_use" && n == "get_tree")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageStop)));
    }

    #[test]
    fn openai_sse_decoder_parses_tool_calls() {
        let mut dec = SseDecoder::new(AssistantProvider::OpenAI, "gpt-5.4".into());
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"run_luau\",\"arguments\":\"{\\\"code\\\":\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"print(1)\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4200,\"completion_tokens\":180,\"prompt_cache_hit_tokens\":3000}}\n\n",
            "data: [DONE]\n\n",
        );
        let evs = dec.push_bytes(sse.as_bytes());
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::ContentStart { tool_name: Some(n), .. } if n == "run_luau")));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageDelta { stop_reason: Some(s) } if s == "tool_use")));
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::Usage {
                input_tokens: Some(4200),
                output_tokens: Some(180),
                cache_read_tokens: Some(3000),
            }
        )));
        assert!(evs.iter().any(|e| matches!(e, StreamEvent::MessageStop)));
    }

    #[test]
    fn parse_models_response_handles_all_three_providers() {
        let ant = parse_models_response(
            AssistantProvider::Anthropic,
            r#"{"data":[{"id":"claude-sonnet-4-6","display_name":"Anthropic Sonnet 4.6"}]}"#,
            false,
        )
        .unwrap();
        assert_eq!(ant.len(), 1);
        assert_eq!(ant[0].id, "claude-sonnet-4-6");
        assert_eq!(ant[0].display_name, "Anthropic Sonnet 4.6");

        let oai = parse_models_response(
            AssistantProvider::OpenAI,
            r#"{"data":[{"id":"whisper-1","created":100},{"id":"gpt-4.1","created":200,"context_length":1047576},{"id":"gpt-5.4","created":300}]}"#,
            true,
        )
        .unwrap();
        assert_eq!(oai.len(), 2);
        assert_eq!(oai[0].id, "gpt-5.4");
        assert_eq!(oai[1].id, "gpt-4.1");
        assert_eq!(oai[1].context_window, Some(1_047_576));

        let gem = parse_models_response(
            AssistantProvider::Gemini,
            r#"{"models":[{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]},{"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","inputTokenLimit":1048576,"supportedGenerationMethods":["generateContent"]}]}"#,
            false,
        )
        .unwrap();
        assert_eq!(gem.len(), 1);
        assert_eq!(gem[0].id, "gemini-2.5-flash");
        assert_eq!(gem[0].display_name, "Gemini 2.5 Flash");
        assert_eq!(gem[0].context_window, Some(1_048_576));
    }
}
