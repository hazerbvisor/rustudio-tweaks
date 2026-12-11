//! Script editor autocomplete and inline suggestions for Luau & Roblox APIs.
//!
//! Honors Studio Settings > Script Editor:
//! - `Enable Autocomplete` (default `true`)
//! - `EnableOnTypeAutocomplete` (default `true`)
//! - `ScriptEditorShouldShowPluginMethods` (default `false`)
//! - `AutocompleteAcceptanceBehavior` (default `3` = InsertOnEnterReplaceOnTab)
//! - Menu colors: `Menu Item Background Color`, `Selected Menu Item Background Color`,
//!   `Primary Text Color`, `Secondary Text Color`, `Selected Text Color`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use egui::text::{CCursor, CCursorRange};
use egui::{Color32, Event, FontId, Key, Pos2, Rect, Sense, Stroke, Vec2};
use rbx_dom_weak::types::{BrickColor, Ref, Variant};
use rbx_dom_weak::{ustr, WeakDom};
use rustudio_core::api::{self, Api, Kind as ApiKind};
use rustudio_engine::theme;

use super::pairs::{self, CursorContext};
use super::{tokenize, Tok};

const MAX_ITEMS: usize = 100;
const POPUP_MAX_VISIBLE_ROWS: usize = 10;
const POPUP_ROW_H: f32 = 22.0;
const POPUP_WIDTH: f32 = 340.0;

// ------------------------------------------------------------------ config

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptBehavior {
    Insert,
    Replace,
    ReplaceOnEnterInsertOnTab,
    InsertOnEnterReplaceOnTab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptKey {
    Enter,
    Tab,
    Click,
}

impl AcceptBehavior {
    pub fn should_replace_word(self, key: AcceptKey) -> bool {
        match (self, key) {
            (_, AcceptKey::Click) => true,
            (AcceptBehavior::Insert, _) => false,
            (AcceptBehavior::Replace, _) => true,
            (AcceptBehavior::ReplaceOnEnterInsertOnTab, AcceptKey::Enter) => true,
            (AcceptBehavior::ReplaceOnEnterInsertOnTab, AcceptKey::Tab) => false,
            (AcceptBehavior::InsertOnEnterReplaceOnTab, AcceptKey::Enter) => false,
            (AcceptBehavior::InsertOnEnterReplaceOnTab, AcceptKey::Tab) => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cfg {
    pub enabled: bool,
    pub on_type: bool,
    pub show_plugin_methods: bool,
    pub acceptance: AcceptBehavior,
}

impl Default for Cfg {
    /// Studio's defaults (`studio_settings_schema.rs`).
    fn default() -> Self {
        Self {
            enabled: true,
            on_type: true,
            show_plugin_methods: false,
            acceptance: AcceptBehavior::InsertOnEnterReplaceOnTab,
        }
    }
}

impl Cfg {
    pub fn from_settings() -> Self {
        use crate::studio_settings::{flag, get, Val};
        let d = Self::default();
        let acceptance = match get("Studio", "AutocompleteAcceptanceBehavior") {
            Some(Val::Enum(0)) => AcceptBehavior::Insert,
            Some(Val::Enum(1)) => AcceptBehavior::Replace,
            Some(Val::Enum(2)) => AcceptBehavior::ReplaceOnEnterInsertOnTab,
            _ => AcceptBehavior::InsertOnEnterReplaceOnTab,
        };
        Self {
            enabled: flag("Studio", "Enable Autocomplete", d.enabled),
            on_type: flag("Studio", "EnableOnTypeAutocomplete", d.on_type),
            show_plugin_methods: flag(
                "Studio",
                "ScriptEditorShouldShowPluginMethods",
                d.show_plugin_methods,
            ),
            acceptance,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ThemeColors {
    pub menu_bg: Color32,
    pub selected_bg: Color32,
    pub primary_text: Color32,
    pub secondary_text: Color32,
    pub selected_text: Color32,
    pub kind_keyword: Color32,
    pub kind_local: Color32,
    pub kind_function: Color32,
    pub kind_method: Color32,
    pub kind_property: Color32,
    pub kind_event: Color32,
    pub kind_service: Color32,
    pub kind_class: Color32,
    pub kind_enum: Color32,
    pub kind_enum_item: Color32,
    pub kind_instance: Color32,
    pub kind_global: Color32,
    pub kind_field: Color32,
    pub kind_type: Color32,
    pub kind_plugin: Color32,
    pub kind_snippet: Color32,
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            menu_bg: Color32::from_rgb(25, 26, 31),
            selected_bg: Color32::from_rgb(0, 39, 184),
            primary_text: Color32::WHITE,
            secondary_text: Color32::from_rgb(106, 111, 129),
            selected_text: Color32::WHITE,
            kind_keyword: ItemKind::Keyword.color(),
            kind_local: ItemKind::Local.color(),
            kind_function: ItemKind::Function.color(),
            kind_method: ItemKind::Method.color(),
            kind_property: ItemKind::Property.color(),
            kind_event: ItemKind::Event.color(),
            kind_service: ItemKind::Service.color(),
            kind_class: ItemKind::Class.color(),
            kind_enum: ItemKind::Enum.color(),
            kind_enum_item: ItemKind::EnumItem.color(),
            kind_instance: ItemKind::Instance.color(),
            kind_global: ItemKind::Global.color(),
            kind_field: ItemKind::Field.color(),
            kind_type: ItemKind::Type.color(),
            kind_plugin: ItemKind::Plugin.color(),
            kind_snippet: ItemKind::Snippet.color(),
        }
    }
}

impl ThemeColors {
    pub fn from_settings() -> Self {
        if let Some(st) = crate::addons::active_script_theme() {
            return Self::from_addon(&st.autocomplete);
        }
        use crate::studio_settings::color;
        let d = Self::default();
        Self {
            menu_bg: color("Studio", "Menu Item Background Color", d.menu_bg),
            selected_bg: color("Studio", "Selected Menu Item Background Color", d.selected_bg),
            primary_text: color("Studio", "Primary Text Color", d.primary_text),
            secondary_text: color("Studio", "Secondary Text Color", d.secondary_text),
            selected_text: color("Studio", "Selected Text Color", d.selected_text),
            ..d
        }
    }

    pub fn from_addon(ac: &rustudio_addons::ScriptAutocompleteColors) -> Self {
        let c = crate::addons::rgba_to_color32;
        Self {
            menu_bg: c(ac.menu_bg),
            selected_bg: c(ac.selected_bg),
            primary_text: c(ac.primary_text),
            secondary_text: c(ac.secondary_text),
            selected_text: c(ac.selected_text),
            kind_keyword: c(ac.kind_keyword),
            kind_local: c(ac.kind_local),
            kind_function: c(ac.kind_function),
            kind_method: c(ac.kind_method),
            kind_property: c(ac.kind_property),
            kind_event: c(ac.kind_event),
            kind_service: c(ac.kind_service),
            kind_class: c(ac.kind_class),
            kind_enum: c(ac.kind_enum),
            kind_enum_item: c(ac.kind_enum_item),
            kind_instance: c(ac.kind_instance),
            kind_global: c(ac.kind_global),
            kind_field: c(ac.kind_field),
            kind_type: c(ac.kind_type),
            kind_plugin: c(ac.kind_plugin),
            kind_snippet: c(ac.kind_snippet),
        }
    }

    pub fn kind_color(&self, kind: ItemKind) -> Color32 {
        match kind {
            ItemKind::Keyword => self.kind_keyword,
            ItemKind::Local => self.kind_local,
            ItemKind::Function => self.kind_function,
            ItemKind::Method => self.kind_method,
            ItemKind::Property => self.kind_property,
            ItemKind::Event => self.kind_event,
            ItemKind::Service => self.kind_service,
            ItemKind::Class => self.kind_class,
            ItemKind::Enum => self.kind_enum,
            ItemKind::EnumItem => self.kind_enum_item,
            ItemKind::Instance => self.kind_instance,
            ItemKind::Global => self.kind_global,
            ItemKind::Field => self.kind_field,
            ItemKind::Type => self.kind_type,
            ItemKind::Plugin => self.kind_plugin,
            ItemKind::Snippet => self.kind_snippet,
        }
    }
}

// ------------------------------------------------------------------ data model

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Keyword,
    Local,
    Function,
    Method,
    Property,
    Event,
    Service,
    Class,
    Enum,
    EnumItem,
    Instance,
    Global,
    Field,
    Type,
    Plugin,
    Snippet,
}

impl ItemKind {
    pub fn from_addon_kind(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "keyword" => ItemKind::Keyword,
            "local" | "variable" | "var" => ItemKind::Local,
            "function" | "fn" => ItemKind::Function,
            "method" => ItemKind::Method,
            "property" | "prop" => ItemKind::Property,
            "event" => ItemKind::Event,
            "service" => ItemKind::Service,
            "class" => ItemKind::Class,
            "enum" => ItemKind::Enum,
            "enum_item" | "enumitem" => ItemKind::EnumItem,
            "instance" => ItemKind::Instance,
            "global" => ItemKind::Global,
            "field" => ItemKind::Field,
            "type" => ItemKind::Type,
            "snippet" => ItemKind::Snippet,
            _ => ItemKind::Plugin,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            ItemKind::Keyword => "kw",
            ItemKind::Local => "v",
            ItemKind::Function => "fn",
            ItemKind::Method => "m",
            ItemKind::Property => "p",
            ItemKind::Event => "ev",
            ItemKind::Service => "S",
            ItemKind::Class => "C",
            ItemKind::Enum => "En",
            ItemKind::EnumItem => "e",
            ItemKind::Instance => "I",
            ItemKind::Global => "G",
            ItemKind::Field => "f",
            ItemKind::Type => "T",
            ItemKind::Plugin => "Pl",
            ItemKind::Snippet => "sn",
        }
    }

    pub fn color(self) -> Color32 {
        match self {
            ItemKind::Keyword => Color32::from_rgb(235, 121, 115),
            ItemKind::Local => Color32::from_rgb(156, 206, 255),
            ItemKind::Function => Color32::from_rgb(250, 228, 170),
            ItemKind::Method => Color32::from_rgb(198, 152, 255),
            ItemKind::Property => Color32::from_rgb(112, 160, 255),
            ItemKind::Event => Color32::from_rgb(245, 178, 72),
            ItemKind::Service => Color32::from_rgb(82, 204, 156),
            ItemKind::Class => Color32::from_rgb(92, 196, 232),
            ItemKind::Enum => Color32::from_rgb(142, 214, 134),
            ItemKind::EnumItem => Color32::from_rgb(168, 224, 160),
            ItemKind::Instance => Color32::from_rgb(104, 214, 190),
            ItemKind::Global => Color32::from_rgb(143, 180, 255),
            ItemKind::Field => Color32::from_rgb(142, 196, 240),
            ItemKind::Type => Color32::from_rgb(82, 139, 255),
            ItemKind::Plugin => Color32::from_rgb(232, 134, 214),
            ItemKind::Snippet => Color32::from_rgb(130, 210, 175),
        }
    }

    fn base_priority(self) -> i32 {
        match self {
            ItemKind::Local => 90,
            ItemKind::Field => 85,
            ItemKind::Instance => 82,
            ItemKind::Method => 80,
            ItemKind::Property => 78,
            ItemKind::Event => 74,
            ItemKind::Function => 72,
            ItemKind::Service => 70,
            ItemKind::Plugin => 68,
            ItemKind::EnumItem => 65,
            ItemKind::Snippet => 62,
            ItemKind::Global => 55,
            ItemKind::Class => 52,
            ItemKind::Enum => 50,
            ItemKind::Type => 48,
            ItemKind::Keyword => 45,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub label: String,
    pub insert_text: String,
    pub kind: ItemKind,
    pub detail: String,
    pub deprecated: bool,
    pub sort_boost: i32,
    /// Optional byte offset overriding `CompletionSpan::replace_start`
    /// (used for `.` → `:` method conversion and `.` → `["..."]` bracket access).
    pub replace_start: Option<usize>,
}

impl Item {
    fn new(label: impl Into<String>, kind: ItemKind, detail: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            insert_text: label.clone(),
            label,
            kind,
            detail: detail.into(),
            deprecated: false,
            sort_boost: 0,
            replace_start: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSpan {
    pub replace_start: usize,
    pub cursor: usize,
    pub word_end: usize,
    pub prefix: String,
}

#[derive(Debug, Default)]
pub struct State {
    pub open: bool,
    pub items: Vec<Item>,
    pub selected: usize,
    pub span: Option<CompletionSpan>,
    pub last_cursor: Option<usize>,
    pub anchor_rect: Option<Rect>,
    pub popup_rect: Option<Rect>,
    scroll_to_selected: bool,
}

impl State {
    pub fn dismiss(&mut self) {
        self.open = false;
        self.items.clear();
        self.selected = 0;
        self.span = None;
        self.popup_rect = None;
        self.scroll_to_selected = false;
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    pub fn refresh(
        &mut self,
        src: &str,
        cursor: usize,
        dom: Option<&WeakDom>,
        script_ref: Option<Ref>,
        plugin_items: &[(String, String)],
        cfg: &Cfg,
        manual: bool,
    ) {
        if !cfg.enabled {
            self.dismiss();
            return;
        }
        let Some((span, items)) = complete(src, cursor, dom, script_ref, plugin_items, cfg, manual)
        else {
            self.dismiss();
            return;
        };
        if items.is_empty() {
            self.dismiss();
            return;
        }
        // Try to preserve selection on the same label if still present.
        let prev_label = self.selected_item().map(|i| i.label.clone());
        self.selected = prev_label
            .and_then(|l| items.iter().position(|i| i.label == l))
            .unwrap_or(0);
        self.items = items;
        self.span = Some(span);
        self.last_cursor = Some(cursor);
        self.open = true;
        self.scroll_to_selected = true;
    }

    /// Merges addon-contributed completion items (from `rustudio.editor.on_complete`)
    /// into the current autocomplete popup.
    pub fn merge_addon_items(
        &mut self,
        addon_items: &[crate::addons::host::AddonCompletionItem],
        src: &str,
        cursor: usize,
    ) {
        if addon_items.is_empty() {
            return;
        }
        let span = self.span.clone().unwrap_or_else(|| {
            let bytes = src.as_bytes();
            let cur = cursor.min(bytes.len());
            let mut start = cur;
            while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
            {
                start -= 1;
            }
            let mut word_end = cur;
            while word_end < bytes.len()
                && (bytes[word_end].is_ascii_alphanumeric() || bytes[word_end] == b'_')
            {
                word_end += 1;
            }
            CompletionSpan {
                replace_start: start,
                cursor: cur,
                word_end,
                prefix: src[start..cur].to_string(),
            }
        });
        let prefix_lower = span.prefix.to_ascii_lowercase();
        let mut added = false;
        for ai in addon_items {
            if !prefix_lower.is_empty()
                && !ai.label.to_ascii_lowercase().starts_with(&prefix_lower)
                && !ai.label.to_ascii_lowercase().contains(&prefix_lower)
            {
                continue;
            }
            if self.items.iter().any(|existing| existing.label == ai.label) {
                continue;
            }
            self.items.push(Item {
                label: ai.label.clone(),
                insert_text: ai.insert_text.clone(),
                kind: ItemKind::from_addon_kind(&ai.kind),
                detail: ai.detail.clone(),
                deprecated: false,
                sort_boost: ai.sort_boost + 10,
                replace_start: None,
            });
            added = true;
        }
        if added {
            self.items.sort_by(|a, b| {
                b.sort_boost
                    .cmp(&a.sort_boost)
                    .then_with(|| b.kind.base_priority().cmp(&a.kind.base_priority()))
                    .then_with(|| a.label.cmp(&b.label))
            });
            self.span = Some(span);
            self.last_cursor = Some(cursor);
            self.open = true;
            self.scroll_to_selected = true;
        }
    }
}

// ------------------------------------------------------------------ context analysis

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessOp {
    Dot,
    Colon,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CompletionCtx {
    Identifier {
        typed_table_alias: Option<String>,
    },
    Member {
        op: AccessOp,
        receiver_end: usize,
        op_pos: usize,
    },
    ServiceString,
    CreatableClassString,
    ClassString,
    BrickColorString,
    ChildNameString {
        receiver_end: usize,
    },
    AttributeNameString {
        receiver_end: usize,
    },
    PropertyNameString {
        receiver_end: usize,
    },
    BracketKeyString {
        receiver_end: usize,
    },
    RequirePathString {
        dir_prefix: String,
    },
    StringUnion {
        inline_options: Vec<String>,
        alias_name: Option<String>,
    },
    HotComment,
    CallbackArg {
        receiver_end: usize,
    },
    TypeAnnotation,
    ModuleTypeAnnotation {
        module_ident: String,
    },
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[derive(Debug, Clone)]
struct ScanTok<'a> {
    range: std::ops::Range<usize>,
    tok: Tok,
    text: &'a str,
}

fn scan_significant(src: &str) -> Vec<ScanTok<'_>> {
    tokenize(src)
        .into_iter()
        .filter(|(r, t)| *t != Tok::Comment && !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
        .map(|(range, tok)| ScanTok {
            text: &src[range.clone()],
            range,
            tok,
        })
        .collect()
}

/// Checks if a string literal starting at `quote_pos` is in a known completion position:
/// `require("...")`, `obj["..."]`, `GetService`, `FindService`, `Instance.new`, `BrickColor.new`,
/// `IsA`, `FindFirstChild*`, `WaitForChild`, `GetAttribute`/`SetAttribute`/`GetAttributeChangedSignal`,
/// `GetPropertyChangedSignal`, or a string-union typed assignment (`local x: Mode = "..."`).
fn detect_string_call_ctx(src: &str, quote_pos: usize) -> Option<CompletionCtx> {
    let tokens = scan_significant(&src[..quote_pos]);
    let last = tokens.last()?;

    // Bracket string indexing: `obj["..."]` / `tbl["..."]`.
    if last.text == "[" {
        let prev = tokens.get(tokens.len().checked_sub(2)?)?;
        return Some(CompletionCtx::BracketKeyString {
            receiver_end: prev.range.end,
        });
    }

    // String-union typed assignment: `local x: Mode = "..."` or `local x: "a" | "b" = "..."`.
    if last.text == "=" {
        if let Some(ctx) = detect_assigned_string_union(&tokens) {
            return Some(ctx);
        }
        return None;
    }

    // Support both parenthesized calls `foo("...")` and paren-less Luau string calls `foo "..."`.
    let (fn_idx, has_paren) = if last.text == "(" {
        (tokens.len().checked_sub(2)?, true)
    } else if matches!(last.tok, Tok::Plain | Tok::Global) {
        (tokens.len() - 1, false)
    } else {
        return None;
    };

    let fn_tok = tokens.get(fn_idx)?;
    let sep_tok = fn_idx.checked_sub(1).and_then(|i| tokens.get(i));
    let obj_tok = fn_idx.checked_sub(2).and_then(|i| tokens.get(i));

    // `require("...")` or `require "..."` (not `obj.require` / `obj:require`).
    if fn_tok.text == "require" && !matches!(sep_tok.map(|t| t.text), Some("." | ":")) {
        return Some(CompletionCtx::RequirePathString {
            dir_prefix: String::new(),
        });
    }

    match (obj_tok.map(|t| t.text), sep_tok.map(|t| t.text), fn_tok.text) {
        (_, Some(":"), "GetService" | "FindService") => Some(CompletionCtx::ServiceString),
        (Some("Instance"), Some("."), "new") => Some(CompletionCtx::CreatableClassString),
        (Some("BrickColor"), Some("."), "new") => Some(CompletionCtx::BrickColorString),
        (
            _,
            Some(":"),
            "IsA"
            | "FindFirstChildOfClass"
            | "FindFirstChildWhichIsA"
            | "FindFirstAncestorOfClass"
            | "FindFirstAncestorWhichIsA",
        ) => Some(CompletionCtx::ClassString),
        (_, Some(":"), "FindFirstChild" | "WaitForChild") => {
            let recv_end = obj_tok?.range.end;
            Some(CompletionCtx::ChildNameString {
                receiver_end: recv_end,
            })
        }
        (
            _,
            Some(":"),
            "GetAttribute" | "SetAttribute" | "GetAttributeChangedSignal",
        ) => {
            let recv_end = obj_tok?.range.end;
            Some(CompletionCtx::AttributeNameString {
                receiver_end: recv_end,
            })
        }
        (_, Some(":"), "GetPropertyChangedSignal") => {
            let recv_end = obj_tok?.range.end;
            Some(CompletionCtx::PropertyNameString {
                receiver_end: recv_end,
            })
        }
        _ => {
            let _ = has_paren;
            None
        }
    }
}

/// Detects `local x: Mode = "..."` or `local x: "fast" | "slow" = "..."` right before `=`.
fn detect_assigned_string_union(tokens: &[ScanTok<'_>]) -> Option<CompletionCtx> {
    let eq_idx = tokens.len().checked_sub(1)?;
    if tokens[eq_idx].text != "=" {
        return None;
    }
    // Walk back to the `:` introducing the type annotation on the same statement.
    let mut colon_idx = None;
    let mut depth = 0i32;
    for j in (0..eq_idx).rev() {
        match tokens[j].text {
            ")" | "}" | "]" => depth += 1,
            "(" | "{" | "[" => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            ":" if depth == 0 => {
                colon_idx = Some(j);
                break;
            }
            "local" | "const" | ";" | "end" | "do" | "then" | "=" if depth == 0 => break,
            _ => {}
        }
    }
    let colon = colon_idx?;
    let ann = &tokens[colon + 1..eq_idx];
    if ann.is_empty() {
        return None;
    }
    // Check inline string literal union: `"a" | "b"`.
    let mut inline_opts = Vec::new();
    let mut all_str_union = true;
    for tk in ann {
        if tk.tok == Tok::Str {
            if let Some(u) = unquote_string(tk.text) {
                inline_opts.push(u.to_string());
            }
        } else if tk.text == "|" || tk.text == "?" {
            continue;
        } else {
            all_str_union = false;
            break;
        }
    }
    if all_str_union && !inline_opts.is_empty() {
        return Some(CompletionCtx::StringUnion {
            inline_options: inline_opts,
            alias_name: None,
        });
    }
    // Named type alias: `local m: Mode = "..."`.
    if ann.len() == 1 && matches!(ann[0].tok, Tok::Plain | Tok::Global) {
        return Some(CompletionCtx::StringUnion {
            inline_options: Vec::new(),
            alias_name: Some(ann[0].text.to_string()),
        });
    }
    None
}

/// Checks if a `.` at `dot_pos` is inside a Luau type annotation (`local x: Mod.` /
/// `function f(a: Mod.)` / `type T = Mod.`), returning the module identifier before `.`.
fn detect_module_type_annotation(src: &str, dot_pos: usize) -> Option<String> {
    let tokens = scan_significant(&src[..dot_pos]);
    let mod_tok = tokens.last()?;
    if !matches!(mod_tok.tok, Tok::Plain | Tok::Global) {
        return None;
    }
    let prev = tokens.len().checked_sub(2).and_then(|i| tokens.get(i))?;
    if prev.text == ":" {
        if is_type_annotation_colon(src, prev.range.start) {
            return Some(mod_tok.text.to_string());
        }
    } else if prev.text == "::" {
        return Some(mod_tok.text.to_string());
    } else if matches!(prev.text, "=" | "|" | "&" | "<" | ",") {
        // Check if inside `type Alias = Mod.` or `local x: A | Mod.` or `function f(): Mod.`
        for j in (0..tokens.len() - 1).rev().take(12) {
            let tk = &tokens[j];
            if matches!(tk.tok, Tok::Keyword | Tok::TypeKeyword) && tk.text == "type" {
                return Some(mod_tok.text.to_string());
            }
            if tk.text == ":" && is_type_annotation_colon(src, tk.range.start) {
                return Some(mod_tok.text.to_string());
            }
            if tk.text == "::" {
                return Some(mod_tok.text.to_string());
            }
            if matches!(tk.text, ";" | "end" | "do" | "then" | "return") {
                break;
            }
        }
    }
    None
}

/// Checks if cursor is directly inside a typed table literal at key position, e.g.
/// `local cfg: MyConfig = { | }` or `local cfg: MyConfig = { Speed = 10, | }`.
fn detect_typed_table_literal_alias(src: &str, replace_start: usize) -> Option<String> {
    let tokens = scan_significant(&src[..replace_start]);
    // Must be right after `{`, `,`, or `;` at the enclosing `{` depth.
    let last = tokens.last()?;
    if !matches!(last.text, "{" | "," | ";") {
        return None;
    }
    let mut depth = 0i32;
    let mut brace_idx = None;
    for j in (0..tokens.len()).rev() {
        match tokens[j].text {
            "}" => depth += 1,
            "{" => {
                if depth == 0 {
                    brace_idx = Some(j);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let bi = brace_idx?;
    // Expect `local name: TypeAlias = {` right before `{`.
    if bi < 3 || tokens[bi - 1].text != "=" {
        return None;
    }
    let ty_tok = &tokens[bi - 2];
    if !matches!(ty_tok.tok, Tok::Plain | Tok::Global) {
        return None;
    }
    if tokens[bi - 3].text != ":" {
        return None;
    }
    Some(ty_tok.text.to_string())
}

/// Checks if cursor is inside a `:Connect(` / `:Once(` / `:ConnectParallel(` argument list.
fn detect_callback_arg_ctx(src: &str, replace_start: usize) -> Option<usize> {
    let tokens = scan_significant(&src[..replace_start]);
    let last = tokens.last()?;
    if last.text != "(" {
        return None;
    }
    let fn_tok = tokens.get(tokens.len().checked_sub(2)?)?;
    let sep_tok = tokens.get(tokens.len().checked_sub(3)?)?;
    let recv_tok = tokens.get(tokens.len().checked_sub(4)?)?;
    if sep_tok.text == ":" && matches!(fn_tok.text, "Connect" | "Once" | "ConnectParallel") {
        return Some(recv_tok.range.end);
    }
    None
}

/// Heuristic: determines whether a `:` at `colon_pos` introduces a Luau type
/// annotation rather than a method call (`obj:Method`).
fn is_type_annotation_colon(src: &str, colon_pos: usize) -> bool {
    let tokens = scan_significant(&src[..colon_pos]);
    let Some(prev) = tokens.last() else {
        return false;
    };
    // `function foo(...): ReturnType`
    if prev.text == ")" {
        // Walk back to matching `(` and check if preceded by `function [name]`.
        let mut depth = 0usize;
        for j in (0..tokens.len()).rev() {
            match tokens[j].text {
                ")" => depth += 1,
                "(" => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        // Look back for `function` keyword before `(`.
                        for k in (0..j).rev().take(4) {
                            if tokens[k].tok == Tok::Keyword && tokens[k].text == "function" {
                                return true;
                            }
                            if matches!(tokens[k].text, ";" | "=" | "\n" | "end" | "do" | "then") {
                                break;
                            }
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
        return false;
    }
    // Must follow an identifier (`local x:` or `function f(x:` or `function f(a, x:`).
    if !matches!(prev.tok, Tok::Plain | Tok::Global) {
        return false;
    }
    let Some(before_ident) = tokens.len().checked_sub(2).and_then(|i| tokens.get(i)) else {
        return false;
    };
    if before_ident.tok == Tok::Keyword && matches!(before_ident.text, "local" | "const") {
        return true;
    }
    // Check if inside `function ...(...)` parameter list or `local a, b:` / `const a, b:`.
    if before_ident.text == "(" || before_ident.text == "," {
        let mut depth = 0i32;
        for j in (0..tokens.len() - 1).rev() {
            match tokens[j].text {
                ")" => depth += 1,
                "(" => {
                    if depth == 0 {
                        // Check if this `(` belongs to `function`.
                        for k in (0..j).rev().take(4) {
                            if tokens[k].tok == Tok::Keyword && tokens[k].text == "function" {
                                return true;
                            }
                            if matches!(tokens[k].text, "=" | ";" | "end" | "do" | "then") {
                                break;
                            }
                        }
                        return false;
                    }
                    depth -= 1;
                }
                "local" | "const" if depth == 0 => return true,
                "=" | ";" | "do" | "then" | "return" if depth == 0 => return false,
                _ => {}
            }
        }
    }
    false
}

/// Analyzes the completion context and replacement span at byte offset `cursor`.
fn analyze_context(src: &str, cursor: usize, manual: bool) -> Option<(CompletionSpan, CompletionCtx)> {
    let b = src.as_bytes();
    let cursor = cursor.min(b.len());
    if !src.is_char_boundary(cursor) {
        return None;
    }

    match pairs::cursor_context(src, cursor) {
        CursorContext::Comment => {
            // Support Luau hotcomment directives (`--!strict`, `--!nonstrict`, `--!native`, etc.).
            let line_start = src[..cursor].rfind('\n').map_or(0, |p| p + 1);
            let before_cursor = &src[line_start..cursor];
            let trimmed = before_cursor.trim_start();
            if let Some(after_bang) = trimmed.strip_prefix("--!") {
                let replace_start = cursor - after_bang.len();
                let mut word_end = cursor;
                while word_end < b.len() && b[word_end] != b'\n' && b[word_end] != b'\r' {
                    word_end += 1;
                }
                return Some((
                    CompletionSpan {
                        replace_start,
                        cursor,
                        word_end,
                        prefix: after_bang.to_string(),
                    },
                    CompletionCtx::HotComment,
                ));
            }
            return None;
        }
        CursorContext::String { quote: None } => return None,
        CursorContext::String { quote: Some(q) } => {
            // Find opening quote on the current line, tracking all quote types
            // so earlier strings containing `q` don't confuse the scan.
            let line_start = src[..cursor].rfind('\n').map_or(0, |p| p + 1);
            let mut active_quote: Option<(u8, usize)> = None;
            let mut i = line_start;
            while i < cursor {
                let c = b[i];
                if let Some((aq, _)) = active_quote {
                    if c == b'\\' {
                        i = (i + 2).min(cursor);
                        continue;
                    }
                    if c == aq {
                        active_quote = None;
                    }
                    i += 1;
                } else if c == b'"' || c == b'\'' || c == b'`' {
                    active_quote = Some((c, i));
                    i += 1;
                } else {
                    i += 1;
                }
            }
            let quote_pos = match active_quote {
                Some((aq, pos)) if aq == q as u8 => pos,
                _ => return None,
            };
            let mut ctx = detect_string_call_ctx(src, quote_pos)?;
            let mut replace_start = quote_pos + 1;
            let mut word_end = cursor;
            while word_end < b.len() && b[word_end] != q as u8 && b[word_end] != b'\n' {
                if matches!(ctx, CompletionCtx::RequirePathString { .. }) && b[word_end] == b'/' {
                    break;
                }
                word_end += 1;
            }
            let full_prefix = &src[replace_start..cursor];
            let prefix = if let CompletionCtx::RequirePathString { ref mut dir_prefix } = ctx {
                if let Some(slash) = full_prefix.rfind('/') {
                    *dir_prefix = full_prefix[..=slash].to_string();
                    replace_start = quote_pos + 1 + slash + 1;
                    full_prefix[slash + 1..].to_string()
                } else {
                    full_prefix.to_string()
                }
            } else {
                full_prefix.to_string()
            };
            return Some((
                CompletionSpan {
                    replace_start,
                    cursor,
                    word_end,
                    prefix,
                },
                ctx,
            ));
        }
        CursorContext::Code => {}
    }

    // Extract identifier around cursor.
    let mut replace_start = cursor;
    while replace_start > 0 && is_ident_byte(b[replace_start - 1]) {
        replace_start -= 1;
    }
    // If prefix starts with a digit (number literal like `123`), don't autocomplete identifiers.
    if replace_start < cursor && b[replace_start].is_ascii_digit() {
        return None;
    }
    let mut word_end = cursor;
    while word_end < b.len() && is_ident_byte(b[word_end]) {
        word_end += 1;
    }
    let prefix = src[replace_start..cursor].to_string();

    // Look backward past horizontal whitespace for `.` or `:`.
    let mut p = replace_start;
    while p > 0 && matches!(b[p - 1], b' ' | b'\t') {
        p -= 1;
    }

    if p > 0 && b[p - 1] == b'.' {
        // Ignore `..` (concat) and `...` (varargs).
        if p >= 2 && b[p - 2] == b'.' {
            if !manual && prefix.is_empty() {
                return None;
            }
            return Some((
                CompletionSpan {
                    replace_start,
                    cursor,
                    word_end,
                    prefix,
                },
                CompletionCtx::Identifier {
                    typed_table_alias: None,
                },
            ));
        }
        // Ignore float literals like `12.` or `3.14`.
        let before_dot = scan_significant(&src[..p - 1]);
        if before_dot.last().is_some_and(|t| t.tok == Tok::Num) {
            return None;
        }
        // Check for module-exported type annotation (`local x: StateModule.`).
        if let Some(module_ident) = detect_module_type_annotation(src, p - 1) {
            return Some((
                CompletionSpan {
                    replace_start,
                    cursor,
                    word_end,
                    prefix,
                },
                CompletionCtx::ModuleTypeAnnotation { module_ident },
            ));
        }
        return Some((
            CompletionSpan {
                replace_start,
                cursor,
                word_end,
                prefix,
            },
            CompletionCtx::Member {
                op: AccessOp::Dot,
                receiver_end: p - 1,
                op_pos: p - 1,
            },
        ));
    }

    if p > 0 && b[p - 1] == b':' {
        // Ignore `::` (Luau type cast) -> treat as type annotation!
        if p >= 2 && b[p - 2] == b':' {
            return Some((
                CompletionSpan {
                    replace_start,
                    cursor,
                    word_end,
                    prefix,
                },
                CompletionCtx::TypeAnnotation,
            ));
        }
        if is_type_annotation_colon(src, p - 1) {
            return Some((
                CompletionSpan {
                    replace_start,
                    cursor,
                    word_end,
                    prefix,
                },
                CompletionCtx::TypeAnnotation,
            ));
        }
        return Some((
            CompletionSpan {
                replace_start,
                cursor,
                word_end,
                prefix,
            },
            CompletionCtx::Member {
                op: AccessOp::Colon,
                receiver_end: p - 1,
                op_pos: p - 1,
            },
        ));
    }

    // Callback autofill inside `:Connect(` / `:Once(` / `:ConnectParallel(`.
    if let Some(receiver_end) = detect_callback_arg_ctx(src, replace_start) {
        return Some((
            CompletionSpan {
                replace_start,
                cursor,
                word_end,
                prefix,
            },
            CompletionCtx::CallbackArg { receiver_end },
        ));
    }

    // Typed table literal key completion (`local cfg: MyConfig = { | }`).
    let typed_table_alias = detect_typed_table_literal_alias(src, replace_start);

    // Bare identifier: only auto-trigger on-type once at least 1 char is typed
    // (or inside a typed table literal when manually triggered).
    if !manual && prefix.is_empty() && typed_table_alias.is_none() {
        return None;
    }

    Some((
        CompletionSpan {
            replace_start,
            cursor,
            word_end,
            prefix,
        },
        CompletionCtx::Identifier { typed_table_alias },
    ))
}

// ------------------------------------------------------------------ type inference & script index

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InferredType {
    Class(String),
    DomInstance(Ref, String),
    Datatype(String),
    /// Event signal with optional `(owner_class, event_name)` for callback autofill.
    Signal(Option<(String, String)>),
    Library(String),
    EnumRoot,
    EnumType(String),
    Table(String),
    /// Exported value of a required `ModuleScript` (by DOM `Ref`), with optional nested subtable path.
    Module(Ref, Option<String>),
    /// Array/list whose elements have the inner type (e.g. `GetPlayers()` -> `Array(Class("Player"))`).
    Array(Box<InferredType>),
}

impl InferredType {
    fn display_name(&self) -> String {
        match self {
            InferredType::Class(c) => c.clone(),
            InferredType::DomInstance(_, c) => c.clone(),
            InferredType::Datatype(d) => d.clone(),
            InferredType::Signal(_) => "RBXScriptSignal".to_string(),
            InferredType::Library(l) => l.clone(),
            InferredType::EnumRoot => "Enums".to_string(),
            InferredType::EnumType(e) => format!("Enum.{e}"),
            InferredType::Table(_) => "table".to_string(),
            InferredType::Module(_, Some(sub)) => format!("module.{sub}"),
            InferredType::Module(_, None) => "module".to_string(),
            InferredType::Array(inner) => format!("{{{}}}", inner.display_name()),
        }
    }
}

#[derive(Debug, Clone)]
struct LocalSym {
    name: String,
    kind: ItemKind,
    detail: String,
    pos: usize,
}

#[derive(Debug, Clone)]
struct TableMember {
    name: String,
    kind: ItemKind,
    detail: String,
    value_type: Option<InferredType>,
}

#[derive(Debug, Clone, Default)]
struct ModuleExports {
    /// Exported table fields/functions/methods on the module root.
    members: Vec<TableMember>,
    /// Nested sub-tables exported by the module (keyed by synthetic subtable name).
    nested_tables: HashMap<String, Vec<TableMember>>,
    /// `export type Foo = ...` type alias names declared in the module.
    exported_types: Vec<String>,
    /// When the module directly returns a non-table value (e.g. re-exported module or service/class).
    direct_type: Option<InferredType>,
}

#[derive(Debug, Default)]
struct ScriptIndex {
    symbols: Vec<LocalSym>,
    var_types: HashMap<String, InferredType>,
    table_members: HashMap<String, Vec<TableMember>>,
    /// Metatable `__index` / prototype parent tables: `child_table -> [parent_table, ...]`.
    table_parents: HashMap<String, Vec<String>>,
    /// Return types for top-level / local functions (`function foo(): ReturnType`).
    fn_return_types: HashMap<String, InferredType>,
    type_aliases: Vec<String>,
    /// `export type Name = ...` names (used when this script is required as a ModuleScript).
    exported_types: Vec<String>,
    /// String-literal union aliases (`type Mode = "fast" | "slow"`).
    string_union_types: HashMap<String, Vec<String>>,
    /// Object type alias fields (`type Config = { Speed: number, Enabled: boolean }`).
    type_alias_fields: HashMap<String, Vec<(String, String)>>,
    /// Lazily populated cache of parsed `ModuleScript` exports.
    module_cache: HashMap<Ref, ModuleExports>,
}

fn unquote_string(s: &str) -> Option<&str> {
    if s.len() >= 2 {
        let b = s.as_bytes();
        if (b[0] == b'"' && b[b.len() - 1] == b'"') || (b[0] == b'\'' && b[b.len() - 1] == b'\'') {
            return Some(&s[1..s.len() - 1]);
        }
    }
    None
}

fn escape_luau_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Extracts a concise leading `--` doc comment immediately above `decl_byte_pos`.
fn leading_doc_comment(src: &str, decl_byte_pos: usize) -> Option<String> {
    let pos = decl_byte_pos.min(src.len());
    let line_start = src[..pos].rfind('\n').map_or(0, |p| p + 1);
    if line_start == 0 {
        return None;
    }
    let mut end = line_start.saturating_sub(1); // right before '\n'
    let mut lines: Vec<&str> = Vec::new();
    for _ in 0..3 {
        let prev_start = src[..end].rfind('\n').map_or(0, |p| p + 1);
        let raw = src[prev_start..end].trim();
        let Some(rest) = raw.strip_prefix("--") else {
            break;
        };
        if rest.starts_with('!') || rest.starts_with("[[") {
            break;
        }
        let cleaned = rest.trim_start_matches('-').trim();
        if !cleaned.is_empty() {
            lines.push(cleaned);
        }
        if prev_start == 0 {
            break;
        }
        end = prev_start - 1;
    }
    if lines.is_empty() {
        return None;
    }
    lines.reverse();
    let joined = lines.join(" ");
    let truncated: String = joined.chars().take(72).collect();
    if truncated.len() < joined.len() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

fn append_doc(base: String, doc: Option<String>) -> String {
    match doc {
        Some(d) if !d.is_empty() => format!("{base} — {d}"),
        _ => base,
    }
}

/// Resolves a Luau string-based `require` path (`./Mod`, `../Shared/Mod`, `@self/Sub`)
/// relative to `script_ref` in `dom`.
fn resolve_string_require_ref(dom: &WeakDom, script_ref: Ref, path: &str) -> Option<Ref> {
    let mut cur: Ref;
    let rest: &str;
    if let Some(after) = path.strip_prefix("@self/") {
        cur = script_ref;
        rest = after;
    } else if path == "@self" {
        return Some(script_ref);
    } else if let Some(after) = path.strip_prefix("./") {
        cur = dom.get_by_ref(script_ref)?.parent();
        rest = after;
    } else if path.starts_with("../") || path == ".." {
        cur = dom.get_by_ref(script_ref)?.parent();
        rest = path;
    } else {
        return None;
    }

    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            let inst = dom.get_by_ref(cur)?;
            let parent = inst.parent();
            if parent.is_none() {
                return None;
            }
            cur = parent;
        } else {
            let (child_ref, _) = find_dom_child_by_name(dom, cur, seg)?;
            cur = child_ref;
        }
    }
    Some(cur)
}

/// Maps an API dump `(Category, Name)` pair into an `InferredType`.
fn api_type_to_inferred(cat: &str, name: &str) -> Option<InferredType> {
    match cat {
        "Class" => Some(InferredType::Class(name.to_string())),
        "Enum" => Some(InferredType::EnumType(name.to_string())),
        "DataType" if is_known_datatype(name) => Some(InferredType::Datatype(name.to_string())),
        "Primitive" if name == "string" => Some(InferredType::Datatype("string".to_string())),
        _ => None,
    }
}

fn resolve_type_name(name: &str, api_db: Option<&Api>) -> Option<InferredType> {
    if name == "RBXScriptSignal" {
        return Some(InferredType::Signal(None));
    }
    if is_known_datatype(name) || name == "string" {
        return Some(InferredType::Datatype(name.to_string()));
    }
    if let Some(api_db) = api_db {
        if api_db.classes.contains_key(name) {
            return Some(InferredType::Class(name.to_string()));
        }
        if api_db.enums.contains_key(name) {
            return Some(InferredType::EnumType(name.to_string()));
        }
    } else if COMMON_CLASSES.contains(&name) || COMMON_SERVICES.contains(&name) {
        return Some(InferredType::Class(name.to_string()));
    }
    None
}

/// Resolves a Luau type annotation starting at `tokens[start]` (handling `TypeName`,
/// `Module.Type`, `Enum.X`, and `{ElemType}`).
fn resolve_type_tokens(
    tokens: &[ScanTok<'_>],
    start: usize,
    idx: &ScriptIndex,
    api_db: Option<&Api>,
) -> Option<InferredType> {
    let first = tokens.get(start)?;
    if first.text == "{" {
        // Array type `{Player}` -> `Array(Class("Player"))`.
        if let Some(inner_tok) = tokens.get(start + 1) {
            if tokens.get(start + 2).is_some_and(|tk| tk.text == "}") {
                if let Some(inner_ty) = resolve_type_name(inner_tok.text, api_db) {
                    return Some(InferredType::Array(Box::new(inner_ty)));
                }
            }
        }
        return None;
    }
    if first.text == "Enum"
        && tokens.get(start + 1).is_some_and(|tk| tk.text == ".")
        && tokens.get(start + 2).is_some()
    {
        return Some(InferredType::EnumType(tokens[start + 2].text.to_string()));
    }
    if let Some(ty) = resolve_type_name(first.text, api_db) {
        return Some(ty);
    }
    if idx.table_members.contains_key(first.text) {
        return Some(InferredType::Table(first.text.to_string()));
    }
    None
}

fn find_dom_child_by_name(dom: &WeakDom, parent: Ref, name: &str) -> Option<(Ref, String)> {
    let inst = dom.get_by_ref(parent)?;
    for &child_ref in inst.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            if child.name == name {
                return Some((child_ref, child.class.to_string()));
            }
        }
    }
    None
}

fn find_dom_child_by_class(dom: &WeakDom, parent: Ref, class: &str) -> Option<(Ref, String)> {
    let inst = dom.get_by_ref(parent)?;
    for &child_ref in inst.children() {
        if let Some(child) = dom.get_by_ref(child_ref) {
            if child.class.as_str() == class {
                return Some((child_ref, child.class.to_string()));
            }
        }
    }
    None
}

fn workspace_type(dom: Option<&WeakDom>) -> InferredType {
    if let Some(dom) = dom {
        if let Some((r, c)) = find_dom_child_by_class(dom, dom.root_ref(), "Workspace") {
            return InferredType::DomInstance(r, c);
        }
    }
    InferredType::Class("Workspace".to_string())
}

fn game_type(dom: Option<&WeakDom>) -> InferredType {
    if let Some(dom) = dom {
        return InferredType::DomInstance(dom.root_ref(), "DataModel".to_string());
    }
    InferredType::Class("DataModel".to_string())
}

fn script_type(dom: Option<&WeakDom>, script_ref: Option<Ref>) -> InferredType {
    if let (Some(dom), Some(r)) = (dom, script_ref) {
        if let Some(inst) = dom.get_by_ref(r) {
            return InferredType::DomInstance(r, inst.class.to_string());
        }
    }
    InferredType::Class("Script".to_string())
}

fn service_type(service_name: &str, dom: Option<&WeakDom>) -> InferredType {
    if let Some(dom) = dom {
        if let Some((r, c)) = find_dom_child_by_class(dom, dom.root_ref(), service_name) {
            return InferredType::DomInstance(r, c);
        }
    }
    InferredType::Class(service_name.to_string())
}

fn is_service_class(name: &str, api_db: Option<&Api>) -> bool {
    if let Some(api_db) = api_db {
        api_db.classes.get(name).is_some_and(|c| c.service)
    } else {
        COMMON_SERVICES.contains(&name)
    }
}

/// Collects all `TableMember`s for `table_name` in `index`, walking metatable
/// `__index` parent links with cycle protection.
fn collect_table_members_with_parents(index: &ScriptIndex, table_name: &str) -> Vec<TableMember> {
    let mut out = Vec::new();
    let mut seen_tables = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut stack = vec![table_name.to_string()];
    while let Some(cur) = stack.pop() {
        if !seen_tables.insert(cur.clone()) {
            continue;
        }
        if let Some(members) = index.table_members.get(&cur) {
            for m in members {
                if seen_names.insert(m.name.clone()) {
                    out.push(m.clone());
                }
            }
        }
        if let Some(parents) = index.table_parents.get(&cur) {
            for p in parents {
                if !seen_tables.contains(p) {
                    stack.push(p.clone());
                }
            }
        }
    }
    out
}

/// Lazily parses and caches a `ModuleScript`'s exported members, nested tables,
/// and `export type` aliases. Guards against cyclic `require()` graphs.
fn get_or_extract_module_exports(
    module_ref: Ref,
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    api_db: Option<&Api>,
    depth: usize,
    visited: &mut HashSet<Ref>,
) -> Option<ModuleExports> {
    if let Some(cached) = index.module_cache.get(&module_ref) {
        return Some(cached.clone());
    }
    if depth >= 4 || !visited.insert(module_ref) {
        return None;
    }
    let dom = dom?;
    let inst = dom.get_by_ref(module_ref)?;
    if inst.class.as_str() != "ModuleScript" {
        return None;
    }
    let Some(Variant::String(source)) = inst.properties.get(&ustr("Source")) else {
        return None;
    };

    let exports = parse_module_exports(source, dom, module_ref, api_db, depth + 1, visited);
    index.module_cache.insert(module_ref, exports.clone());
    Some(exports)
}

/// Rewrites references to the module's own returned table name (`Table(ret_ident)`)
/// into `Module(module_ref, ...)` so cross-script callers can keep stepping into
/// returned objects (e.g. `local obj = Enemy.new(); obj:TakeDamage()`).
fn rewrite_module_self_type(
    ty: InferredType,
    module_ref: Ref,
    ret_ident: Option<&str>,
    nested_keys: &HashSet<String>,
) -> InferredType {
    match ty {
        InferredType::Table(ref tname) => {
            if ret_ident.is_some_and(|r| r == tname) {
                InferredType::Module(module_ref, None)
            } else if nested_keys.contains(tname) {
                InferredType::Module(module_ref, Some(tname.clone()))
            } else {
                ty
            }
        }
        InferredType::Array(inner) => InferredType::Array(Box::new(rewrite_module_self_type(
            *inner,
            module_ref,
            ret_ident,
            nested_keys,
        ))),
        other => other,
    }
}

/// Parses a `ModuleScript`'s source to extract its returned table members,
/// nested sub-tables, direct re-exported type, and `export type` aliases.
fn parse_module_exports(
    source: &str,
    dom: &WeakDom,
    module_ref: Ref,
    api_db: Option<&Api>,
    depth: usize,
    visited: &mut HashSet<Ref>,
) -> ModuleExports {
    let mut mod_idx = build_script_index_inner(source, source.len(), Some(dom), Some(module_ref), api_db);
    let tokens = scan_significant(source);

    // Find the top-level `return <expr>` statement (depth 0 block nesting).
    let mut block_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut top_return: Option<usize> = None;
    let mut last_return: Option<usize> = None;
    for (ti, tk) in tokens.iter().enumerate() {
        match tk.text {
            "(" | "{" | "[" => paren_depth += 1,
            ")" | "}" | "]" => paren_depth = (paren_depth - 1).max(0),
            _ if tk.tok == Tok::Keyword => match tk.text {
                "function" | "if" | "for" | "while" | "repeat" => block_depth += 1,
                "do" => {
                    // Standalone `do ... end` (not `for ... do` or `while ... do`) is rare at top level;
                    // `for`/`while` already incremented block_depth.
                }
                "end" | "until" => block_depth = (block_depth - 1).max(0),
                "return" => {
                    last_return = Some(ti);
                    if block_depth == 0 && paren_depth == 0 {
                        top_return = Some(ti);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    let mut exports = ModuleExports {
        exported_types: mod_idx.exported_types.clone(),
        ..Default::default()
    };

    let Some(ret_idx) = top_return.or(last_return) else {
        return exports;
    };
    let expr_start = ret_idx + 1;
    if expr_start >= tokens.len() {
        return exports;
    }

    // 1. `return { ... }` inline table literal.
    if tokens[expr_start].text == "{" {
        let mut nested = HashMap::new();
        let members = scan_table_literal_fields_rich(
            source,
            &tokens[expr_start..],
            "__return",
            &mut mod_idx,
            Some(dom),
            Some(module_ref),
            api_db,
            &mut nested,
        );
        let nested_keys: HashSet<String> = nested.keys().cloned().collect();
        exports.members = members
            .into_iter()
            .map(|mut m| {
                m.value_type = m
                    .value_type
                    .map(|t| rewrite_module_self_type(t, module_ref, None, &nested_keys));
                m
            })
            .collect();
        for (k, v) in nested {
            let rewritten = v
                .into_iter()
                .map(|mut m| {
                    m.value_type = m
                        .value_type
                        .map(|t| rewrite_module_self_type(t, module_ref, None, &nested_keys));
                    m
                })
                .collect();
            exports.nested_tables.insert(k, rewritten);
        }
        return exports;
    }

    // 2. `return setmetatable({ ... }, Mt)`
    if tokens[expr_start].text == "setmetatable"
        && tokens.get(expr_start + 1).is_some_and(|t| t.text == "(")
    {
        let close = skip_balanced(&tokens, expr_start + 1, "(", ")");
        if close > expr_start + 2 {
            let inner = &tokens[expr_start + 2..close - 1];
            let (arg1, arg2) = split_first_top_level_arg(inner);
            let mut combined = Vec::new();
            let mut nested = HashMap::new();
            if arg1.first().is_some_and(|t| t.text == "{") {
                combined.extend(scan_table_literal_fields_rich(
                    source,
                    arg1,
                    "__return",
                    &mut mod_idx,
                    Some(dom),
                    Some(module_ref),
                    api_db,
                    &mut nested,
                ));
            } else if arg1.len() == 1 {
                combined.extend(collect_table_members_with_parents(&mod_idx, arg1[0].text));
            }
            if let Some(mt_name) = extract_metatable_index_target(arg2) {
                for m in collect_table_members_with_parents(&mod_idx, &mt_name) {
                    if !combined.iter().any(|e| e.name == m.name) {
                        combined.push(m);
                    }
                }
            }
            exports.members = combined;
            exports.nested_tables = nested;
            return exports;
        }
    }

    // 3. `return Ident` (e.g. `local M = {} ... return M`).
    let expr_end = find_expr_end(&tokens, expr_start);
    let ret_expr = &tokens[expr_start..expr_end];
    if ret_expr.len() == 1 && matches!(ret_expr[0].tok, Tok::Plain | Tok::Global) {
        let ret_name = ret_expr[0].text;
        // If `ret_name` is itself a re-exported Module or non-Table type:
        if let Some(ty) = mod_idx.var_types.get(ret_name).cloned() {
            match ty {
                InferredType::Module(other_ref, sub) => {
                    if let Some(other_exp) =
                        get_or_extract_module_exports(other_ref, &mut mod_idx, Some(dom), api_db, depth, visited)
                    {
                        if let Some(sub_key) = sub {
                            if let Some(sub_m) = other_exp.nested_tables.get(&sub_key) {
                                exports.members = sub_m.clone();
                                exports.nested_tables = other_exp.nested_tables;
                                return exports;
                            }
                        } else {
                            let mut merged = other_exp;
                            for et in mod_idx.exported_types {
                                if !merged.exported_types.contains(&et) {
                                    merged.exported_types.push(et);
                                }
                            }
                            return merged;
                        }
                    }
                }
                InferredType::Table(_) => {}
                other => {
                    exports.direct_type = Some(other);
                    return exports;
                }
            }
        }

        let raw_members = collect_table_members_with_parents(&mod_idx, ret_name);
        // Gather any nested sub-tables referenced by `raw_members` (or prefixed with `ret_name.`).
        let mut nested_keys: HashSet<String> = HashSet::new();
        let prefix_dot = format!("{ret_name}.");
        for k in mod_idx.table_members.keys() {
            if k.starts_with(&prefix_dot) {
                nested_keys.insert(k.clone());
            }
        }
        for m in &raw_members {
            if let Some(InferredType::Table(ref t)) = m.value_type {
                if t != ret_name && mod_idx.table_members.contains_key(t) {
                    nested_keys.insert(t.clone());
                }
            }
        }
        exports.members = raw_members
            .into_iter()
            .map(|mut m| {
                m.value_type = m
                    .value_type
                    .map(|t| rewrite_module_self_type(t, module_ref, Some(ret_name), &nested_keys));
                m
            })
            .collect();
        for nk in &nested_keys {
            let sub_members = collect_table_members_with_parents(&mod_idx, nk)
                .into_iter()
                .map(|mut m| {
                    m.value_type = m
                        .value_type
                        .map(|t| rewrite_module_self_type(t, module_ref, Some(ret_name), &nested_keys));
                    m
                })
                .collect();
            exports.nested_tables.insert(nk.clone(), sub_members);
        }
        return exports;
    }

    // 4. General expression return (`return require(...)`, `return game:GetService(...)`, etc.).
    if let Some(ret_ty) = eval_chain_inner(ret_expr, &mut mod_idx, Some(dom), Some(module_ref), api_db, depth, visited) {
        if let InferredType::Module(other_ref, None) = ret_ty {
            if let Some(mut other_exp) =
                get_or_extract_module_exports(other_ref, &mut mod_idx, Some(dom), api_db, depth, visited)
            {
                for et in mod_idx.exported_types {
                    if !other_exp.exported_types.contains(&et) {
                        other_exp.exported_types.push(et);
                    }
                }
                return other_exp;
            }
        }
        exports.direct_type = Some(ret_ty);
    }

    exports
}

/// Splits a token slice inside `(...)` at the first top-level comma into `(arg1, arg2)`.
fn split_first_top_level_arg<'a>(tokens: &'a [ScanTok<'a>]) -> (&'a [ScanTok<'a>], &'a [ScanTok<'a>]) {
    let mut depth = 0usize;
    for (i, tk) in tokens.iter().enumerate() {
        match tk.text {
            "(" | "{" | "[" => depth += 1,
            ")" | "}" | "]" => depth = depth.saturating_sub(1),
            "," if depth == 0 => return (&tokens[..i], &tokens[i + 1..]),
            _ => {}
        }
    }
    (tokens, &[])
}

/// Given the second argument tokens of `setmetatable(t, mt)`, extracts the base
/// table identifier if `mt` is `Class` or `{ __index = Class }`.
fn extract_metatable_index_target(mt_tokens: &[ScanTok<'_>]) -> Option<String> {
    if mt_tokens.is_empty() {
        return None;
    }
    if mt_tokens.len() == 1 && matches!(mt_tokens[0].tok, Tok::Plain | Tok::Global) {
        return Some(mt_tokens[0].text.to_string());
    }
    if mt_tokens[0].text == "{" {
        let mut depth = 0usize;
        for (i, tk) in mt_tokens.iter().enumerate() {
            match tk.text {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth = depth.saturating_sub(1),
                "__index" if depth == 1 => {
                    if mt_tokens.get(i + 1).is_some_and(|t| t.text == "=") {
                        if let Some(target) = mt_tokens.get(i + 2) {
                            if matches!(target.tok, Tok::Plain | Tok::Global) {
                                return Some(target.text.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Resolves a single member step (`base.member` or `base:method(arg)`).
fn step_type(
    base: &InferredType,
    op: AccessOp,
    member: &str,
    first_str_arg: Option<&str>,
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    api_db: Option<&Api>,
    depth: usize,
    visited: &mut HashSet<Ref>,
) -> Option<InferredType> {
    // Unwrap a Module whose return value is a direct non-table type (e.g. a service or class).
    if let InferredType::Module(mref, None) = base {
        if let Some(exp) = get_or_extract_module_exports(*mref, index, dom, api_db, depth, visited) {
            if let Some(direct) = exp.direct_type {
                return step_type(&direct, op, member, first_str_arg, index, dom, api_db, depth, visited);
            }
        }
    }

    match op {
        AccessOp::Colon => {
            // Method calls on DataModel / Instance / Signal / Datatypes / Tables / Modules.
            match base {
                InferredType::DomInstance(r, class) => match member {
                    "GetService" | "FindService" if class == "DataModel" => {
                        first_str_arg.map(|s| service_type(s, dom))
                    }
                    "Clone" => Some(InferredType::Class(class.clone())),
                    "FindFirstChild" | "WaitForChild" => {
                        if let (Some(dom), Some(name)) = (dom, first_str_arg) {
                            if let Some((cr, cc)) = find_dom_child_by_name(dom, *r, name) {
                                return Some(InferredType::DomInstance(cr, cc));
                            }
                        }
                        Some(InferredType::Class("Instance".to_string()))
                    }
                    "FindFirstChildOfClass"
                    | "FindFirstChildWhichIsA"
                    | "FindFirstAncestorOfClass"
                    | "FindFirstAncestorWhichIsA" => {
                        first_str_arg.map(|c| InferredType::Class(c.to_string()))
                    }
                    "GetPlayers" if class == "Players" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Player".to_string()))))
                    }
                    "GetChildren" | "GetDescendants" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Instance".to_string()))))
                    }
                    "GetTagged" if class == "CollectionService" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Instance".to_string()))))
                    }
                    "Create" if class == "TweenService" => {
                        Some(InferredType::Class("Tween".to_string()))
                    }
                    "Raycast" if class == "Workspace" => {
                        Some(InferredType::Datatype("RaycastResult".to_string()))
                    }
                    "GetPropertyChangedSignal" | "GetAttributeChangedSignal" => {
                        Some(InferredType::Signal(None))
                    }
                    _ => api_db
                        .and_then(|db| db.lookup(class, member))
                        .and_then(|(_, m)| m.return_type.as_ref())
                        .and_then(|(cat, name)| api_type_to_inferred(cat, name)),
                },
                InferredType::Class(class) => match member {
                    "GetService" | "FindService" if class == "DataModel" => {
                        first_str_arg.map(|s| service_type(s, dom))
                    }
                    "Clone" => Some(InferredType::Class(class.clone())),
                    "FindFirstChild" | "WaitForChild" => {
                        Some(InferredType::Class("Instance".to_string()))
                    }
                    "FindFirstChildOfClass"
                    | "FindFirstChildWhichIsA"
                    | "FindFirstAncestorOfClass"
                    | "FindFirstAncestorWhichIsA" => {
                        first_str_arg.map(|c| InferredType::Class(c.to_string()))
                    }
                    "GetPlayers" if class == "Players" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Player".to_string()))))
                    }
                    "GetChildren" | "GetDescendants" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Instance".to_string()))))
                    }
                    "GetTagged" if class == "CollectionService" => {
                        Some(InferredType::Array(Box::new(InferredType::Class("Instance".to_string()))))
                    }
                    "Create" if class == "TweenService" => {
                        Some(InferredType::Class("Tween".to_string()))
                    }
                    "Raycast" if class == "Workspace" => {
                        Some(InferredType::Datatype("RaycastResult".to_string()))
                    }
                    "GetPropertyChangedSignal" | "GetAttributeChangedSignal" => {
                        Some(InferredType::Signal(None))
                    }
                    _ => api_db
                        .and_then(|db| db.lookup(class, member))
                        .and_then(|(_, m)| m.return_type.as_ref())
                        .and_then(|(cat, name)| api_type_to_inferred(cat, name)),
                },
                InferredType::Signal(_) => match member {
                    "Connect" | "Once" | "ConnectParallel" => {
                        Some(InferredType::Datatype("RBXScriptConnection".to_string()))
                    }
                    _ => None,
                },
                InferredType::Datatype(dt) => match (dt.as_str(), member) {
                    ("Vector3", "Cross" | "Lerp" | "Abs" | "Ceil" | "Floor" | "Sign" | "Max" | "Min") => {
                        Some(InferredType::Datatype("Vector3".to_string()))
                    }
                    ("Vector2", "Lerp" | "Abs" | "Ceil" | "Floor" | "Sign" | "Max" | "Min") => {
                        Some(InferredType::Datatype("Vector2".to_string()))
                    }
                    ("CFrame", "Inverse" | "Lerp" | "Orthonormalize" | "ToWorldSpace" | "ToObjectSpace") => {
                        Some(InferredType::Datatype("CFrame".to_string()))
                    }
                    ("CFrame", "PointToWorldSpace" | "PointToObjectSpace" | "VectorToWorldSpace" | "VectorToObjectSpace") => {
                        Some(InferredType::Datatype("Vector3".to_string()))
                    }
                    ("Color3", "Lerp") => Some(InferredType::Datatype("Color3".to_string())),
                    ("UDim2", "Lerp") => Some(InferredType::Datatype("UDim2".to_string())),
                    ("Random", "NextUnitVector") => Some(InferredType::Datatype("Vector3".to_string())),
                    ("Random", "Clone") => Some(InferredType::Datatype("Random".to_string())),
                    _ => None,
                },
                InferredType::Table(tname) => collect_table_members_with_parents(index, tname)
                    .into_iter()
                    .find(|m| m.name == member)
                    .and_then(|m| m.value_type),
                InferredType::Module(mref, sub) => {
                    let exp = get_or_extract_module_exports(*mref, index, dom, api_db, depth, visited)?;
                    let list = match sub {
                        Some(sk) => exp.nested_tables.get(sk)?,
                        None => &exp.members,
                    };
                    list.iter().find(|m| m.name == member).and_then(|m| m.value_type.clone())
                }
                _ => None,
            }
        }
        AccessOp::Dot => match base {
            InferredType::Library(lib) => {
                if lib == "Instance" && member == "new" {
                    return first_str_arg.map(|c| InferredType::Class(c.to_string()));
                }
                if is_known_datatype(lib) {
                    return Some(InferredType::Datatype(lib.clone()));
                }
                None
            }
            InferredType::EnumRoot => Some(InferredType::EnumType(member.to_string())),
            InferredType::DomInstance(r, class) => {
                if member == "Parent" {
                    if let Some(dom) = dom {
                        if let Some(inst) = dom.get_by_ref(*r) {
                            let p = inst.parent();
                            if let Some(parent) = dom.get_by_ref(p) {
                                return Some(InferredType::DomInstance(p, parent.class.to_string()));
                            }
                        }
                    }
                    return Some(InferredType::Class("Instance".to_string()));
                }
                // Check API member first (property or event).
                if let Some(api_db) = api_db {
                    if let Some((_, m)) = api_db.lookup(class, member) {
                        match m.kind {
                            ApiKind::Event => {
                                return Some(InferredType::Signal(Some((
                                    class.clone(),
                                    member.to_string(),
                                ))));
                            }
                            ApiKind::Property => {
                                if let Some(vc) = &m.value_class {
                                    return Some(InferredType::Class(vc.clone()));
                                }
                                if let Some((cat, name)) = &m.value_type {
                                    if let Some(inferred) = api_type_to_inferred(cat, name) {
                                        return Some(inferred);
                                    }
                                }
                                if let Some(dt) = known_property_datatype(class, member) {
                                    return Some(InferredType::Datatype(dt.to_string()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                // Check DOM child by name!
                if let Some(dom) = dom {
                    if let Some((cr, cc)) = find_dom_child_by_name(dom, *r, member) {
                        return Some(InferredType::DomInstance(cr, cc));
                    }
                }
                // On DataModel, allow `game.Players`, `game.TweenService`, etc.
                if class == "DataModel" && is_service_class(member, api_db) {
                    return Some(service_type(member, dom));
                }
                if let Some(dt) = known_property_datatype(class, member) {
                    return Some(InferredType::Datatype(dt.to_string()));
                }
                None
            }
            InferredType::Class(class) => {
                if let Some(api_db) = api_db {
                    if let Some((_, m)) = api_db.lookup(class, member) {
                        match m.kind {
                            ApiKind::Event => {
                                return Some(InferredType::Signal(Some((
                                    class.clone(),
                                    member.to_string(),
                                ))));
                            }
                            ApiKind::Property => {
                                if let Some(vc) = &m.value_class {
                                    return Some(InferredType::Class(vc.clone()));
                                }
                                if let Some((cat, name)) = &m.value_type {
                                    if let Some(inferred) = api_type_to_inferred(cat, name) {
                                        return Some(inferred);
                                    }
                                }
                                if let Some(dt) = known_property_datatype(class, member) {
                                    return Some(InferredType::Datatype(dt.to_string()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if class == "DataModel" && is_service_class(member, api_db) {
                    return Some(service_type(member, dom));
                }
                if let Some(dt) = known_property_datatype(class, member) {
                    return Some(InferredType::Datatype(dt.to_string()));
                }
                None
            }
            InferredType::Datatype(dt) => match (dt.as_str(), member) {
                ("Vector3", "Unit") => Some(InferredType::Datatype("Vector3".to_string())),
                ("Vector2", "Unit") => Some(InferredType::Datatype("Vector2".to_string())),
                ("CFrame", "Position" | "LookVector" | "RightVector" | "UpVector" | "XVector" | "YVector" | "ZVector") => {
                    Some(InferredType::Datatype("Vector3".to_string()))
                }
                ("CFrame", "Rotation") => Some(InferredType::Datatype("CFrame".to_string())),
                ("BrickColor", "Color") => Some(InferredType::Datatype("Color3".to_string())),
                ("UDim2", "X" | "Y" | "Width" | "Height") => {
                    Some(InferredType::Datatype("UDim".to_string()))
                }
                ("Ray", "Origin" | "Direction") => Some(InferredType::Datatype("Vector3".to_string())),
                ("Ray", "Unit") => Some(InferredType::Datatype("Ray".to_string())),
                ("Rect", "Min" | "Max") => Some(InferredType::Datatype("Vector2".to_string())),
                ("RaycastResult", "Instance") => Some(InferredType::Class("BasePart".to_string())),
                ("RaycastResult", "Position" | "Normal") => {
                    Some(InferredType::Datatype("Vector3".to_string()))
                }
                _ => None,
            },
            InferredType::Table(tname) => {
                let nested_key = format!("{tname}.{member}");
                if index.table_members.contains_key(&nested_key) {
                    return Some(InferredType::Table(nested_key));
                }
                collect_table_members_with_parents(index, tname)
                    .into_iter()
                    .find(|m| m.name == member)
                    .and_then(|m| m.value_type)
            }
            InferredType::Module(mref, sub) => {
                let exp = get_or_extract_module_exports(*mref, index, dom, api_db, depth, visited)?;
                let list = match sub {
                    Some(sk) => exp.nested_tables.get(sk)?,
                    None => &exp.members,
                };
                list.iter().find(|m| m.name == member).and_then(|m| m.value_type.clone())
            }
            _ => None,
        },
    }
}

/// Evaluates a postfix chain starting at `tokens[start..end]`, e.g.
/// `game:GetService("TweenService")`, `require(replicatedStorage.modules.stateModule)`,
/// `setmetatable({}, Enemy)`, `script.Parent.Part.Touched`, `Instance.new("Part")`.
fn eval_chain(
    tokens: &[ScanTok<'_>],
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    api_db: Option<&Api>,
) -> Option<InferredType> {
    let mut visited = HashSet::new();
    eval_chain_inner(tokens, index, dom, script_ref, api_db, 0, &mut visited)
}

fn eval_chain_inner(
    tokens: &[ScanTok<'_>],
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    api_db: Option<&Api>,
    depth: usize,
    visited: &mut HashSet<Ref>,
) -> Option<InferredType> {
    if tokens.is_empty() {
        return None;
    }
    // Literal string.
    if tokens.len() == 1 && tokens[0].tok == Tok::Str {
        return Some(InferredType::Datatype("string".to_string()));
    }

    let root = tokens[0].text;

    // `require(...)` or `require "./Path"`.
    if root == "require" {
        let (mod_ty, next_i) = if tokens.get(1).is_some_and(|t| t.text == "(") {
            let close = skip_balanced(tokens, 1, "(", ")");
            if close <= 2 {
                return None;
            }
            let inner = &tokens[2..close - 1];
            let mty = if inner.len() == 1 && inner[0].tok == Tok::Str {
                let path = unquote_string(inner[0].text)?;
                let target_ref = resolve_string_require_ref(dom?, script_ref?, path)?;
                InferredType::Module(target_ref, None)
            } else {
                match eval_chain_inner(inner, index, dom, script_ref, api_db, depth, visited)? {
                    InferredType::DomInstance(r, _) => InferredType::Module(r, None),
                    _ => return None,
                }
            };
            (mty, close)
        } else if tokens.get(1).is_some_and(|t| t.tok == Tok::Str) {
            let path = unquote_string(tokens[1].text)?;
            let target_ref = resolve_string_require_ref(dom?, script_ref?, path)?;
            (InferredType::Module(target_ref, None), 2)
        } else {
            return None;
        };

        let mut cur = mod_ty;
        let mut i = next_i;
        while i < tokens.len() {
            if let Some((next_cur, next_idx)) =
                eval_chain_step(tokens, i, &cur, index, dom, api_db, depth, visited)
            {
                cur = next_cur;
                i = next_idx;
            } else {
                return None;
            }
        }
        return Some(cur);
    }

    // `setmetatable(tbl, mt)` -> resolve `mt` / `{ __index = Base }`.
    if root == "setmetatable" && tokens.get(1).is_some_and(|t| t.text == "(") {
        let close = skip_balanced(tokens, 1, "(", ")");
        if close > 2 {
            let inner = &tokens[2..close - 1];
            let (_, arg2) = split_first_top_level_arg(inner);
            if let Some(mt_name) = extract_metatable_index_target(arg2) {
                let base_ty = index
                    .var_types
                    .get(&mt_name)
                    .cloned()
                    .unwrap_or_else(|| InferredType::Table(mt_name));
                let mut cur = base_ty;
                let mut i = close;
                while i < tokens.len() {
                    if let Some((next_cur, next_idx)) =
                        eval_chain_step(tokens, i, &cur, index, dom, api_db, depth, visited)
                    {
                        cur = next_cur;
                        i = next_idx;
                    } else {
                        return None;
                    }
                }
                return Some(cur);
            }
        }
        return None;
    }

    // Direct call to a local/top-level function with known return type: `getPart()`.
    if tokens.get(1).is_some_and(|t| t.text == "(") {
        if let Some(ret_ty) = index.fn_return_types.get(root).cloned() {
            let mut cur = ret_ty;
            let mut i = skip_balanced(tokens, 1, "(", ")");
            while i < tokens.len() {
                if let Some((next_cur, next_idx)) =
                    eval_chain_step(tokens, i, &cur, index, dom, api_db, depth, visited)
                {
                    cur = next_cur;
                    i = next_idx;
                } else {
                    return None;
                }
            }
            return Some(cur);
        }
    }

    // Resolve root identifier.
    let mut cur = if let Some(t) = index.var_types.get(root) {
        t.clone()
    } else if index.table_members.contains_key(root) {
        InferredType::Table(root.to_string())
    } else {
        match root {
            "game" => game_type(dom),
            "workspace" | "Workspace" => workspace_type(dom),
            "script" => script_type(dom, script_ref),
            "Enum" => InferredType::EnumRoot,
            lib if is_library_name(lib) => InferredType::Library(lib.to_string()),
            _ => return None,
        }
    };

    let mut i = 1usize;
    while i < tokens.len() {
        if tokens[i].text == "(" {
            i = skip_balanced(tokens, i, "(", ")");
            continue;
        }
        let Some((next_cur, next_idx)) =
            eval_chain_step(tokens, i, &cur, index, dom, api_db, depth, visited)
        else {
            return None;
        };
        cur = next_cur;
        i = next_idx;
    }
    Some(cur)
}

/// Evaluates one postfix step (`.member`, `:method(...)`, or `["key"]`) starting at `tokens[i]`.
fn eval_chain_step(
    tokens: &[ScanTok<'_>],
    mut i: usize,
    cur: &InferredType,
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    api_db: Option<&Api>,
    depth: usize,
    visited: &mut HashSet<Ref>,
) -> Option<(InferredType, usize)> {
    let sep = tokens[i].text;
    // Bracket string index: `obj["Child Name"]`.
    if sep == "[" {
        if let Some(key_tok) = tokens.get(i + 1) {
            if key_tok.tok == Tok::Str && tokens.get(i + 2).is_some_and(|t| t.text == "]") {
                let member = unquote_string(key_tok.text)?;
                let next_cur =
                    step_type(cur, AccessOp::Dot, member, None, index, dom, api_db, depth, visited)?;
                return Some((next_cur, i + 3));
            }
        }
        return None;
    }

    let op = match sep {
        "." => AccessOp::Dot,
        ":" => AccessOp::Colon,
        _ => return None,
    };
    let member_tok = tokens.get(i + 1)?;
    let member = member_tok.text;
    i += 2;

    // Check for immediate call arguments `("Arg", ...)`.
    let mut first_str_arg = None;
    if i < tokens.len() && tokens[i].text == "(" {
        if let Some(arg_tok) = tokens.get(i + 1) {
            if arg_tok.tok == Tok::Str {
                first_str_arg = unquote_string(arg_tok.text);
            }
        }
        i = skip_balanced(tokens, i, "(", ")");
    } else if i < tokens.len() && tokens[i].tok == Tok::Str {
        // Luau allows `game:GetService "TweenService"` without parens.
        first_str_arg = unquote_string(tokens[i].text);
        i += 1;
    }

    let next_cur = step_type(cur, op, member, first_str_arg, index, dom, api_db, depth, visited)?;
    Some((next_cur, i))
}

fn skip_balanced(tokens: &[ScanTok<'_>], open_idx: usize, open: &str, close: &str) -> usize {
    let mut depth = 0usize;
    let mut j = open_idx;
    while j < tokens.len() {
        if tokens[j].text == open {
            depth += 1;
        } else if tokens[j].text == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return j + 1;
            }
        }
        j += 1;
    }
    tokens.len()
}

/// Extracts the postfix chain tokens ending at the end of `tokens`.
fn extract_trailing_chain<'a>(tokens: &'a [ScanTok<'a>]) -> &'a [ScanTok<'a>] {
    if tokens.is_empty() {
        return &[];
    }
    let mut idx = tokens.len();
    loop {
        if idx == 0 {
            break;
        }
        let prev = &tokens[idx - 1];
        if prev.text == ")" || prev.text == "]" {
            let (open, close) = if prev.text == ")" { ("(", ")") } else { ("[", "]") };
            let mut depth = 0usize;
            let mut j = idx;
            let mut matched = false;
            while j > 0 {
                j -= 1;
                if tokens[j].text == close {
                    depth += 1;
                } else if tokens[j].text == open {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        idx = j;
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                break;
            }
            // After matching `(...)`, expect an identifier or string before it.
            if idx > 0 && matches!(tokens[idx - 1].tok, Tok::Plain | Tok::Global) {
                idx -= 1;
            } else {
                break;
            }
        } else if matches!(prev.tok, Tok::Plain | Tok::Global | Tok::Str) {
            idx -= 1;
        } else {
            break;
        }

        // If preceded by `.` or `:`, continue backward through the chain.
        if idx > 0 && matches!(tokens[idx - 1].text, "." | ":") {
            idx -= 1;
        } else {
            break;
        }
    }
    &tokens[idx..]
}

/// Scans `src` for local variables, functions, parameters, loop variables,
/// type aliases, table fields, metatable inheritance, and inferred variable types.
fn build_script_index(
    src: &str,
    cursor: usize,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    api_db: Option<&Api>,
) -> ScriptIndex {
    build_script_index_inner(src, cursor, dom, script_ref, api_db)
}

/// Parses an optional `: ReturnType` right after a function's `)` parameter list.
fn parse_fn_return_type(
    tokens: &[ScanTok<'_>],
    src: &str,
    after_params: usize,
    idx: &ScriptIndex,
    api_db: Option<&Api>,
) -> (Option<InferredType>, Option<String>, usize) {
    if tokens.get(after_params).is_some_and(|tk| tk.text == ":") {
        let ty_start = after_params + 1;
        let ty_end = skip_scan_type(
            tokens,
            src,
            ty_start,
            &["local", "const", "return", "if", "for", "while", "repeat", "end", "function", ";"],
        );
        let inferred = resolve_type_tokens(tokens, ty_start, idx, api_db);
        let raw_str = if ty_start < ty_end {
            Some(
                tokens[ty_start..ty_end]
                    .iter()
                    .map(|t| t.text)
                    .collect::<Vec<_>>()
                    .join(""),
            )
        } else {
            None
        };
        return (inferred, raw_str, ty_end);
    }
    (None, None, after_params)
}

/// Lightweight lookahead inside a function body starting at `body_start` to detect
/// `return setmetatable(..., Class)` or `return self` (when `self = setmetatable(..., Class)`).
fn infer_constructor_return_table(tokens: &[ScanTok<'_>], body_start: usize, owner_table: &str) -> Option<String> {
    let limit = (body_start + 80).min(tokens.len());
    let mut depth = 1i32;
    let mut self_class: Option<String> = None;
    let mut j = body_start;
    while j < limit && depth > 0 {
        let tk = &tokens[j];
        if tk.tok == Tok::Keyword {
            match tk.text {
                "function" | "if" | "for" | "while" | "repeat" => depth += 1,
                "end" | "until" => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                "return" if depth == 1 => {
                    if let Some(next) = tokens.get(j + 1) {
                        if next.text == "setmetatable"
                            && tokens.get(j + 2).is_some_and(|t| t.text == "(")
                        {
                            let close = skip_balanced(tokens, j + 2, "(", ")");
                            if close > j + 3 {
                                let (_, arg2) = split_first_top_level_arg(&tokens[j + 3..close - 1]);
                                if let Some(target) = extract_metatable_index_target(arg2) {
                                    return Some(target);
                                }
                            }
                        } else if next.text == "self" {
                            return self_class.or_else(|| Some(owner_table.to_string()));
                        }
                    }
                }
                _ => {}
            }
        } else if tk.text == "self"
            && tokens.get(j + 1).is_some_and(|t| t.text == "=")
            && tokens.get(j + 2).is_some_and(|t| t.text == "setmetatable")
            && tokens.get(j + 3).is_some_and(|t| t.text == "(")
        {
            let close = skip_balanced(tokens, j + 3, "(", ")");
            if close > j + 4 {
                let (_, arg2) = split_first_top_level_arg(&tokens[j + 4..close - 1]);
                if let Some(target) = extract_metatable_index_target(arg2) {
                    self_class = Some(target);
                }
            }
        }
        j += 1;
    }
    None
}

fn build_script_index_inner(
    src: &str,
    cursor: usize,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    api_db: Option<&Api>,
) -> ScriptIndex {
    let tokens = scan_significant(src);
    let mut idx = ScriptIndex::default();
    let mut i = 0usize;

    while i < tokens.len() {
        let t = &tokens[i];

        // `export type Name = ...` or `type Name = ...`
        if matches!(t.tok, Tok::Keyword | Tok::TypeKeyword) && t.text == "type" {
            let is_exported = i > 0 && tokens[i - 1].text == "export";
            if let Some(name_tok) = tokens.get(i + 1) {
                if matches!(name_tok.tok, Tok::Plain | Tok::Global)
                    && tokens.get(i + 2).is_some_and(|n| n.text == "=" || n.text == "<")
                {
                    let alias_name = name_tok.text.to_string();
                    idx.type_aliases.push(alias_name.clone());
                    if is_exported {
                        idx.exported_types.push(alias_name.clone());
                    }
                    // Find `=` (skip optional `<T, ...>` generic params).
                    let mut eq_idx = i + 2;
                    if tokens[eq_idx].text == "<" {
                        eq_idx = skip_balanced(&tokens, eq_idx, "<", ">");
                    }
                    if tokens.get(eq_idx).is_some_and(|tk| tk.text == "=") {
                        let rhs_start = eq_idx + 1;
                        let rhs_end = skip_scan_type(
                            &tokens,
                            src,
                            rhs_start,
                            &["local", "const", "function", "type", "export", "return", "if", "for", "while", "end", ";"],
                        );
                        let rhs = &tokens[rhs_start..rhs_end];
                        // Check for string literal union: `type Mode = "fast" | "slow"`.
                        if !rhs.is_empty() {
                            let mut str_opts = Vec::new();
                            let mut all_str = true;
                            for tk in rhs {
                                if tk.tok == Tok::Str {
                                    if let Some(u) = unquote_string(tk.text) {
                                        str_opts.push(u.to_string());
                                    }
                                } else if matches!(tk.text, "|" | "?") {
                                    continue;
                                } else {
                                    all_str = false;
                                    break;
                                }
                            }
                            if all_str && !str_opts.is_empty() {
                                idx.string_union_types.insert(alias_name.clone(), str_opts);
                            } else if rhs.first().is_some_and(|tk| tk.text == "{") {
                                // Object type alias: `type Config = { Speed: number, Enabled: boolean }`.
                                let mut fields = Vec::new();
                                let mut depth = 0usize;
                                let mut k = 0usize;
                                while k < rhs.len() {
                                    match rhs[k].text {
                                        "{" | "(" | "[" | "<" => depth += 1,
                                        "}" | ")" | "]" => {
                                            depth = depth.saturating_sub(1);
                                            if depth == 0 {
                                                break;
                                            }
                                        }
                                        ">" if !is_scan_arrow_gt(rhs, k) => {
                                            depth = depth.saturating_sub(1);
                                        }
                                        _ if depth == 1
                                            && matches!(rhs[k].tok, Tok::Plain | Tok::Global)
                                            && rhs.get(k + 1).is_some_and(|tk| tk.text == ":") =>
                                        {
                                            let fname = rhs[k].text.to_string();
                                            let ftype = rhs
                                                .get(k + 2)
                                                .map(|tk| tk.text.to_string())
                                                .unwrap_or_else(|| "any".to_string());
                                            fields.push((fname, ftype));
                                        }
                                        _ => {}
                                    }
                                    k += 1;
                                }
                                if !fields.is_empty() {
                                    idx.type_alias_fields.insert(alias_name, fields);
                                }
                            }
                        }
                        i = rhs_end.max(i + 2);
                        continue;
                    }
                    i += 2;
                    continue;
                }
            }
        }

        // `local function name(params...): RetType` / `const function name(params...): RetType`
        if t.tok == Tok::Keyword
            && matches!(t.text, "local" | "const")
            && tokens
                .get(i + 1)
                .is_some_and(|n| n.tok == Tok::Keyword && n.text == "function")
        {
            let decl_kw = t.text;
            let decl_pos = t.range.start;
            if let Some(name_tok) = tokens.get(i + 2) {
                if matches!(name_tok.tok, Tok::Plain | Tok::Global) {
                    let (params, after_params) = parse_param_list(&tokens, i + 3, api_db);
                    let (ret_ty, ret_str, next_i) =
                        parse_fn_return_type(&tokens, src, after_params, &idx, api_db);
                    let sig = format!(
                        "({})",
                        params.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    let base_detail = match &ret_str {
                        Some(r) => format!("{decl_kw} function{sig} -> {r}"),
                        None => format!("{decl_kw} function{sig}"),
                    };
                    if let Some(rty) = ret_ty {
                        idx.fn_return_types.insert(name_tok.text.to_string(), rty);
                    }
                    idx.symbols.push(LocalSym {
                        name: name_tok.text.to_string(),
                        kind: ItemKind::Function,
                        detail: append_doc(base_detail, leading_doc_comment(src, decl_pos)),
                        pos: name_tok.range.start,
                    });
                    for (pname, pty) in params {
                        let detail = match &pty {
                            Some(ty) => format!("param : {}", ty.display_name()),
                            None => "param".to_string(),
                        };
                        if name_tok.range.start <= cursor {
                            if let Some(ty) = pty {
                                idx.var_types.insert(pname.clone(), ty);
                            }
                        }
                        idx.symbols.push(LocalSym {
                            name: pname,
                            kind: ItemKind::Local,
                            detail,
                            pos: name_tok.range.start,
                        });
                    }
                    i = next_i;
                    continue;
                }
            }
        }

        // `function foo(...)` / `function T.foo(...)` / `function T:bar(...)` / `function A.B.foo(...)`
        if t.tok == Tok::Keyword && t.text == "function" {
            let decl_pos = t.range.start;
            if let Some(first) = tokens.get(i + 1) {
                if matches!(first.tok, Tok::Plain | Tok::Global) {
                    // Collect dotted/colon path segments: `A.B.foo` or `A.B:bar`.
                    let mut segs: Vec<&str> = vec![first.text];
                    let mut final_sep: Option<&str> = None;
                    let mut k = i + 2;
                    while k + 1 < tokens.len() {
                        let sep = tokens[k].text;
                        let nxt = &tokens[k + 1];
                        if sep == "." && matches!(nxt.tok, Tok::Plain | Tok::Global) {
                            segs.push(nxt.text);
                            final_sep = Some(".");
                            k += 2;
                        } else if sep == ":" && matches!(nxt.tok, Tok::Plain | Tok::Global) {
                            segs.push(nxt.text);
                            final_sep = Some(":");
                            k += 2;
                            break;
                        } else {
                            break;
                        }
                    }

                    if segs.len() >= 2 {
                        let sep_str = final_sep.unwrap_or(".");
                        let member_name = segs.pop().unwrap();
                        let owner_key = segs.join(".");
                        let (params, after_params) = parse_param_list(&tokens, k, api_db);
                        let (mut ret_ty, ret_str, next_i) =
                            parse_fn_return_type(&tokens, src, after_params, &idx, api_db);
                        if ret_ty.is_none() {
                            if let Some(ctor_cls) =
                                infer_constructor_return_table(&tokens, next_i, &owner_key)
                            {
                                ret_ty = Some(InferredType::Table(ctor_cls));
                            }
                        }
                        let sig = format!(
                            "({})",
                            params.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(", ")
                        );
                        let mkind = if sep_str == ":" {
                            ItemKind::Method
                        } else {
                            ItemKind::Function
                        };
                        let base_detail = match &ret_str {
                            Some(r) => format!("{owner_key}{sep_str}{member_name}{sig} -> {r}"),
                            None => format!("{owner_key}{sep_str}{member_name}{sig}"),
                        };
                        idx.table_members
                            .entry(owner_key.clone())
                            .or_default()
                            .push(TableMember {
                                name: member_name.to_string(),
                                kind: mkind,
                                detail: append_doc(base_detail, leading_doc_comment(src, decl_pos)),
                                value_type: ret_ty,
                            });
                        if sep_str == ":" && first.range.start <= cursor {
                            idx.var_types
                                .insert("self".to_string(), InferredType::Table(owner_key));
                        }
                        for (pname, pty) in params {
                            let detail = match &pty {
                                Some(ty) => format!("param : {}", ty.display_name()),
                                None => "param".to_string(),
                            };
                            if first.range.start <= cursor {
                                if let Some(ty) = pty {
                                    idx.var_types.insert(pname.clone(), ty);
                                }
                            }
                            idx.symbols.push(LocalSym {
                                name: pname,
                                kind: ItemKind::Local,
                                detail,
                                pos: first.range.start,
                            });
                        }
                        i = next_i;
                        continue;
                    }

                    // Plain `function foo(...)`
                    let (params, after_params) = parse_param_list(&tokens, i + 2, api_db);
                    let (ret_ty, ret_str, next_i) =
                        parse_fn_return_type(&tokens, src, after_params, &idx, api_db);
                    let sig = format!(
                        "({})",
                        params.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    let base_detail = match &ret_str {
                        Some(r) => format!("function{sig} -> {r}"),
                        None => format!("function{sig}"),
                    };
                    if let Some(rty) = ret_ty {
                        idx.fn_return_types.insert(first.text.to_string(), rty);
                    }
                    idx.symbols.push(LocalSym {
                        name: first.text.to_string(),
                        kind: ItemKind::Function,
                        detail: append_doc(base_detail, leading_doc_comment(src, decl_pos)),
                        pos: first.range.start,
                    });
                    for (pname, pty) in params {
                        let detail = match &pty {
                            Some(ty) => format!("param : {}", ty.display_name()),
                            None => "param".to_string(),
                        };
                        if first.range.start <= cursor {
                            if let Some(ty) = pty {
                                idx.var_types.insert(pname.clone(), ty);
                            }
                        }
                        idx.symbols.push(LocalSym {
                            name: pname,
                            kind: ItemKind::Local,
                            detail,
                            pos: first.range.start,
                        });
                    }
                    i = next_i;
                    continue;
                } else if first.text == "(" {
                    // Anonymous function `function(a, b)`
                    let (params, next_i) = parse_param_list(&tokens, i + 1, api_db);
                    for (pname, pty) in params {
                        let detail = match &pty {
                            Some(ty) => format!("param : {}", ty.display_name()),
                            None => "param".to_string(),
                        };
                        if t.range.start <= cursor {
                            if let Some(ty) = pty {
                                idx.var_types.insert(pname.clone(), ty);
                            }
                        }
                        idx.symbols.push(LocalSym {
                            name: pname,
                            kind: ItemKind::Local,
                            detail,
                            pos: t.range.start,
                        });
                    }
                    i = next_i;
                    continue;
                }
            }
        }

        // `local a[: Type], b[: Type] = rhs` / `const a[: Type], b[: Type] = rhs`
        if t.tok == Tok::Keyword && matches!(t.text, "local" | "const") {
            let decl_kw = t.text;
            let decl_pos = t.range.start;
            let mut j = i + 1;
            let mut bindings: Vec<(String, Option<InferredType>, usize)> = Vec::new();
            while j < tokens.len() {
                if !matches!(tokens[j].tok, Tok::Plain | Tok::Global) {
                    break;
                }
                let vname = tokens[j].text.to_string();
                let vpos = tokens[j].range.start;
                j += 1;
                let mut ann = None;
                if tokens.get(j).is_some_and(|tk| tk.text == ":") {
                    j += 1;
                    ann = resolve_type_tokens(&tokens, j, &idx, api_db);
                    j = skip_scan_type(&tokens, src, j, &[",", "=", ";", "then", "do"]);
                }
                bindings.push((vname, ann, vpos));
                if tokens.get(j).is_some_and(|tk| tk.text == ",") {
                    j += 1;
                } else {
                    break;
                }
            }

            if !bindings.is_empty() {
                let mut first_rhs_ty: Option<InferredType> = None;
                let mut first_is_fn = false;
                if tokens.get(j).is_some_and(|tk| tk.text == "=") {
                    let rhs_start = j + 1;
                    let rhs_end = find_expr_end(&tokens, rhs_start);
                    let rhs = &tokens[rhs_start..rhs_end];
                    if let Some(first_tok) = rhs.first() {
                        if first_tok.tok == Tok::Keyword && first_tok.text == "function" {
                            first_is_fn = true;
                            let (_, after_params) = parse_param_list(rhs, 1, api_db);
                            let (ret_ty, _, _) =
                                parse_fn_return_type(rhs, src, after_params, &idx, api_db);
                            if let Some(rty) = ret_ty {
                                idx.fn_return_types.insert(bindings[0].0.clone(), rty);
                            }
                        } else if first_tok.text == "{" {
                            let tbl_name = bindings[0].0.clone();
                            let mut nested = HashMap::new();
                            let fields = scan_table_literal_fields_rich(
                                src,
                                rhs,
                                &tbl_name,
                                &mut idx,
                                dom,
                                script_ref,
                                api_db,
                                &mut nested,
                            );
                            idx.table_members.entry(tbl_name.clone()).or_default().extend(fields);
                            for (nk, nv) in nested {
                                idx.table_members.entry(nk).or_default().extend(nv);
                            }
                            first_rhs_ty = Some(InferredType::Table(tbl_name));
                        } else if first_tok.text == "setmetatable"
                            && rhs.get(1).is_some_and(|tk| tk.text == "(")
                        {
                            let close = skip_balanced(rhs, 1, "(", ")");
                            if close > 2 {
                                let inner = &rhs[2..close - 1];
                                let (arg1, arg2) = split_first_top_level_arg(inner);
                                let tbl_name = bindings[0].0.clone();
                                let mt_target = extract_metatable_index_target(arg2);
                                if arg1.first().is_some_and(|tk| tk.text == "{") {
                                    let mut nested = HashMap::new();
                                    let fields = scan_table_literal_fields_rich(
                                        src,
                                        arg1,
                                        &tbl_name,
                                        &mut idx,
                                        dom,
                                        script_ref,
                                        api_db,
                                        &mut nested,
                                    );
                                    if !fields.is_empty() || tbl_name != "self" {
                                        idx.table_members
                                            .entry(tbl_name.clone())
                                            .or_default()
                                            .extend(fields);
                                        for (nk, nv) in nested {
                                            idx.table_members.entry(nk).or_default().extend(nv);
                                        }
                                        if let Some(ref mt) = mt_target {
                                            idx.table_parents
                                                .entry(tbl_name.clone())
                                                .or_default()
                                                .push(mt.clone());
                                        }
                                        first_rhs_ty = Some(if tbl_name == "self" {
                                            mt_target
                                                .map(InferredType::Table)
                                                .unwrap_or_else(|| InferredType::Table(tbl_name))
                                        } else {
                                            InferredType::Table(tbl_name)
                                        });
                                    } else if let Some(mt) = mt_target {
                                        first_rhs_ty = Some(InferredType::Table(mt));
                                    }
                                } else {
                                    first_rhs_ty =
                                        eval_chain(rhs, &mut idx, dom, script_ref, api_db);
                                }
                            }
                        } else {
                            first_rhs_ty = eval_chain(rhs, &mut idx, dom, script_ref, api_db);
                        }
                    }
                }

                let doc = leading_doc_comment(src, decl_pos);
                for (bi, (vname, ann, vpos)) in bindings.into_iter().enumerate() {
                    let inferred = ann.or_else(|| if bi == 0 { first_rhs_ty.clone() } else { None });
                    let kind = if bi == 0 && first_is_fn {
                        ItemKind::Function
                    } else {
                        ItemKind::Local
                    };
                    let base_detail = match (&inferred, kind) {
                        (Some(ty), _) => format!("{decl_kw} : {}", ty.display_name()),
                        (None, ItemKind::Function) => format!("{decl_kw} function"),
                        (None, _) => decl_kw.to_string(),
                    };
                    let detail = if bi == 0 {
                        append_doc(base_detail, doc.clone())
                    } else {
                        base_detail
                    };
                    if let Some(ty) = inferred {
                        if vpos <= cursor || !idx.var_types.contains_key(&vname) {
                            idx.var_types.insert(vname.clone(), ty);
                        }
                    }
                    idx.symbols.push(LocalSym {
                        name: vname,
                        kind,
                        detail,
                        pos: vpos,
                    });
                }
                i = j;
                continue;
            }
        }

        // `for i = ...` or `for k, v in expr do`
        if t.tok == Tok::Keyword && t.text == "for" {
            let mut j = i + 1;
            let mut loop_vars: Vec<(String, Option<InferredType>, usize)> = Vec::new();
            while j < tokens.len() && matches!(tokens[j].tok, Tok::Plain | Tok::Global) {
                let vname = tokens[j].text.to_string();
                let vpos = tokens[j].range.start;
                j += 1;
                let mut ann = None;
                if tokens.get(j).is_some_and(|tk| tk.text == ":") {
                    ann = resolve_type_tokens(&tokens, j + 1, &idx, api_db);
                    j = skip_scan_type(&tokens, src, j + 1, &[",", "=", "in", "do"]);
                }
                loop_vars.push((vname, ann, vpos));
                if tokens.get(j).is_some_and(|tk| tk.text == ",") {
                    j += 1;
                } else {
                    break;
                }
            }
            // Infer `for k, v in ipairs(expr)` / `for k, v in pairs(expr)` / `for k, v in expr`.
            let mut val_inferred: Option<InferredType> = None;
            if tokens.get(j).is_some_and(|tk| tk.tok == Tok::Keyword && tk.text == "in") {
                let iter_start = j + 1;
                let mut iter_end = iter_start;
                let mut pdepth = 0usize;
                while iter_end < tokens.len() {
                    match tokens[iter_end].text {
                        "(" | "[" | "{" => pdepth += 1,
                        ")" | "]" | "}" => pdepth = pdepth.saturating_sub(1),
                        "do" if pdepth == 0 && tokens[iter_end].tok == Tok::Keyword => break,
                        _ => {}
                    }
                    iter_end += 1;
                }
                let mut iter_slice = &tokens[iter_start..iter_end];
                if iter_slice.len() >= 3
                    && matches!(iter_slice[0].text, "ipairs" | "pairs")
                    && iter_slice[1].text == "("
                {
                    let close = skip_balanced(iter_slice, 1, "(", ")");
                    if close > 2 {
                        iter_slice = &iter_slice[2..close - 1];
                    }
                }
                if let Some(InferredType::Array(elem)) =
                    eval_chain(iter_slice, &mut idx, dom, script_ref, api_db)
                {
                    val_inferred = Some(*elem);
                }
            }
            for (vi, (vname, ann, vpos)) in loop_vars.into_iter().enumerate() {
                let inferred = ann.or_else(|| if vi == 1 { val_inferred.clone() } else { None });
                let detail = match &inferred {
                    Some(ty) => format!("loop var : {}", ty.display_name()),
                    None => "loop var".to_string(),
                };
                if let Some(ty) = inferred {
                    if vpos <= cursor {
                        idx.var_types.insert(vname.clone(), ty);
                    }
                }
                idx.symbols.push(LocalSym {
                    name: vname,
                    kind: ItemKind::Local,
                    detail,
                    pos: vpos,
                });
            }
            i = j;
            continue;
        }

        // Standalone `setmetatable(t, mt)` links metatable parent for OOP inheritance.
        if t.text == "setmetatable" && tokens.get(i + 1).is_some_and(|tk| tk.text == "(") {
            let close = skip_balanced(&tokens, i + 1, "(", ")");
            if close > i + 2 {
                let (arg1, arg2) = split_first_top_level_arg(&tokens[i + 2..close - 1]);
                if arg1.len() == 1 && matches!(arg1[0].tok, Tok::Plain | Tok::Global) {
                    if let Some(mt_target) = extract_metatable_index_target(arg2) {
                        idx.table_parents
                            .entry(arg1[0].text.to_string())
                            .or_default()
                            .push(mt_target);
                    }
                }
            }
            i = close;
            continue;
        }

        // Table field assignment `T.field = ...` / `A.B.field = ...` / `self.field = ...`
        if matches!(t.tok, Tok::Plain | Tok::Global)
            && tokens.get(i + 1).is_some_and(|tk| tk.text == ".")
        {
            let mut segs: Vec<&str> = vec![t.text];
            let mut k = i + 1;
            while k + 1 < tokens.len()
                && tokens[k].text == "."
                && matches!(tokens[k + 1].tok, Tok::Plain | Tok::Global)
            {
                segs.push(tokens[k + 1].text);
                k += 2;
            }
            if segs.len() >= 2 && tokens.get(k).is_some_and(|tk| tk.text == "=") {
                let decl_pos = t.range.start;
                let field = segs.pop().unwrap().to_string();
                let mut tbl = segs.join(".");
                if tbl == "self" {
                    if let Some(InferredType::Table(owner)) = idx.var_types.get("self").cloned() {
                        tbl = owner;
                    }
                }
                let rhs_start = k + 1;
                let rhs_end = find_expr_end(&tokens, rhs_start);
                let rhs = &tokens[rhs_start..rhs_end];

                // Track `Child.__index = Base` inheritance.
                if field == "__index"
                    && rhs.len() == 1
                    && matches!(rhs[0].tok, Tok::Plain | Tok::Global)
                    && rhs[0].text != tbl
                {
                    idx.table_parents
                        .entry(tbl.clone())
                        .or_default()
                        .push(rhs[0].text.to_string());
                }

                let is_fn = rhs
                    .first()
                    .is_some_and(|tk| tk.tok == Tok::Keyword && tk.text == "function");
                let (kind, detail, value_type) = if is_fn {
                    let (params, after_params) = parse_param_list(rhs, 1, api_db);
                    let (ret_ty, ret_str, _) =
                        parse_fn_return_type(rhs, src, after_params, &idx, api_db);
                    let sig = format!(
                        "({})",
                        params.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    let base = match &ret_str {
                        Some(r) => format!("{tbl}.{field}{sig} -> {r}"),
                        None => format!("{tbl}.{field}{sig}"),
                    };
                    (
                        ItemKind::Function,
                        append_doc(base, leading_doc_comment(src, decl_pos)),
                        ret_ty,
                    )
                } else if rhs.first().is_some_and(|tk| tk.text == "{") {
                    let nested_key = format!("{tbl}.{field}");
                    let mut nested = HashMap::new();
                    let sub_fields = scan_table_literal_fields_rich(
                        src,
                        rhs,
                        &nested_key,
                        &mut idx,
                        dom,
                        script_ref,
                        api_db,
                        &mut nested,
                    );
                    idx.table_members
                        .entry(nested_key.clone())
                        .or_default()
                        .extend(sub_fields);
                    for (nk, nv) in nested {
                        idx.table_members.entry(nk).or_default().extend(nv);
                    }
                    (
                        ItemKind::Field,
                        append_doc(format!("{tbl}.{field} : table"), leading_doc_comment(src, decl_pos)),
                        Some(InferredType::Table(nested_key)),
                    )
                } else {
                    let vty = eval_chain(rhs, &mut idx, dom, script_ref, api_db);
                    let base = match &vty {
                        Some(ty) => format!("{tbl} field : {}", ty.display_name()),
                        None => format!("{tbl} field"),
                    };
                    (
                        ItemKind::Field,
                        append_doc(base, leading_doc_comment(src, decl_pos)),
                        vty,
                    )
                };

                idx.table_members.entry(tbl).or_default().push(TableMember {
                    name: field,
                    kind,
                    detail,
                    value_type,
                });
                i = k + 1;
                continue;
            }
        }

        i += 1;
    }

    idx
}

fn is_scan_arrow_gt(tokens: &[ScanTok<'_>], idx: usize) -> bool {
    idx > 0
        && tokens[idx].text == ">"
        && tokens[idx - 1].text == "-"
        && tokens[idx - 1].range.end == tokens[idx].range.start
}

fn skip_scan_type(tokens: &[ScanTok<'_>], src: &str, mut j: usize, stop_words: &[&str]) -> usize {
    let mut depth = 0i32;
    while j < tokens.len() {
        let txt = tokens[j].text;
        match txt {
            "(" | "{" | "<" => depth += 1,
            ")" | "}" => {
                if depth > 0 {
                    depth -= 1;
                } else {
                    break;
                }
            }
            ">" if !is_scan_arrow_gt(tokens, j) => {
                if depth > 0 {
                    depth -= 1;
                } else {
                    break;
                }
            }
            _ if depth == 0 && stop_words.contains(&txt) => break,
            _ => {
                if depth == 0
                    && j > 0
                    && src[tokens[j - 1].range.end..tokens[j].range.start].contains('\n')
                    && !matches!(txt, "|" | "&" | "?" | ".")
                    && !(txt == "-" && tokens.get(j + 1).is_some_and(|nt| nt.text == ">" && tokens[j].range.end == nt.range.start))
                    && !matches!(tokens[j - 1].text, "|" | "&" | ":" | "::")
                    && !is_scan_arrow_gt(tokens, j - 1)
                {
                    break;
                }
            }
        }
        j += 1;
    }
    j
}

fn parse_param_list(
    tokens: &[ScanTok<'_>],
    mut start: usize,
    api_db: Option<&Api>,
) -> (Vec<(String, Option<InferredType>)>, usize) {
    let mut params = Vec::new();
    // Skip optional generic type parameter list `<T, U...>`.
    if tokens.get(start).is_some_and(|t| t.text == "<") {
        let mut gd = 0i32;
        while start < tokens.len() {
            if tokens[start].text == "<" {
                gd += 1;
            } else if tokens[start].text == ">" && !is_scan_arrow_gt(tokens, start) {
                gd -= 1;
                start += 1;
                if gd <= 0 {
                    break;
                }
                continue;
            }
            start += 1;
        }
    }
    if tokens.get(start).is_none_or(|t| t.text != "(") {
        return (params, start);
    }
    let mut j = start + 1;
    let mut depth = 1usize;
    while j < tokens.len() && depth > 0 {
        match tokens[j].text {
            "(" | "{" | "<" => depth += 1,
            ")" | "}" => {
                depth -= 1;
                if depth == 0 {
                    j += 1;
                    break;
                }
            }
            ">" if !is_scan_arrow_gt(tokens, j) => {
                depth = depth.saturating_sub(1);
            }
            "," => {}
            name if depth == 1 && matches!(tokens[j].tok, Tok::Plain | Tok::Global) => {
                let mut ann = None;
                if tokens.get(j + 1).is_some_and(|tk| tk.text == ":") {
                    if let Some(tt) = tokens.get(j + 2) {
                        ann = resolve_type_name(tt.text, api_db);
                    }
                    j += 2;
                    // Skip complex type annotations until `,` or `)` at depth 1.
                    let mut td = 0i32;
                    while j + 1 < tokens.len() {
                        let next = tokens[j + 1].text;
                        if td == 0 && matches!(next, "," | ")") {
                            break;
                        }
                        if matches!(next, "(" | "{" | "<") {
                            td += 1;
                        } else if matches!(next, ")" | "}")
                            || (next == ">" && !is_scan_arrow_gt(tokens, j + 1))
                        {
                            td = (td - 1).max(0);
                        }
                        j += 1;
                    }
                }
                params.push((name.to_string(), ann));
            }
            _ => {}
        }
        j += 1;
    }
    (params, j)
}

fn find_expr_end(tokens: &[ScanTok<'_>], start: usize) -> usize {
    let mut j = start;
    let mut depth = 0usize;
    while j < tokens.len() {
        let tk = &tokens[j];
        match tk.text {
            "(" | "[" | "{" => {
                if depth == 0 && j > start {
                    let prev = &tokens[j - 1];
                    let attaches = matches!(
                        prev.text,
                        "." | ":" | "(" | "[" | "{" | "+" | "-" | "*" | "/" | ".." | ")" | "]"
                    ) || matches!(prev.tok, Tok::Plain | Tok::Global);
                    if !attaches {
                        break;
                    }
                }
                depth += 1;
                j += 1;
                continue;
            }
            ")" | "]" | "}" => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                j += 1;
                continue;
            }
            "," | ";" if depth == 0 => break,
            _ if depth == 0 && matches!(tk.tok, Tok::Keyword | Tok::TypeKeyword) => {
                if matches!(
                    tk.text,
                    "local" | "const" | "function" | "if" | "for" | "while" | "repeat" | "return"
                        | "end" | "else" | "elseif" | "until" | "do" | "then" | "type" | "export"
                ) {
                    break;
                }
            }
            _ => {}
        }
        // Stop if a new statement starts on the next line (no operator connecting).
        if depth == 0 && j > start {
            let prev = &tokens[j - 1];
            let continues = matches!(prev.text, "." | ":" | "(" | "[" | "{" | "+" | "-" | "*" | "/" | "..")
                || matches!(tk.text, "." | ":")
                || (tk.tok == Tok::Str && matches!(prev.tok, Tok::Plain | Tok::Global));
            if !continues {
                break;
            }
        }
        j += 1;
    }
    j
}

/// Scans a table literal `{ ... }` starting at `tokens[0] == "{"`, extracting:
/// - identifier keys (`foo = ...`) and bracketed string keys (`["foo bar"] = ...`)
/// - function parameter signatures & optional return types (`foo = function(a, b): Part ... end`)
/// - nested table literals (`sub = { x = 1 }`) into `nested_out`
/// - inferred field value types via `eval_chain` (e.g. `helper = require(...)`)
/// - leading `--` doc comments above keys.
fn scan_table_literal_fields_rich(
    src: &str,
    tokens: &[ScanTok<'_>],
    owner_key: &str,
    idx: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    api_db: Option<&Api>,
    nested_out: &mut HashMap<String, Vec<TableMember>>,
) -> Vec<TableMember> {
    let mut out = Vec::new();
    if tokens.first().is_none_or(|t| t.text != "{") {
        return out;
    }
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok_txt = tokens[i].text;
        if depth == 1 {
            // Check for `ident = rhs` or `["str"] = rhs`.
            let key_match: Option<(String, usize, usize)> = if matches!(
                tokens[i].tok,
                Tok::Plain | Tok::Global
            ) && tokens.get(i + 1).is_some_and(|tk| tk.text == "=")
            {
                Some((tokens[i].text.to_string(), tokens[i].range.start, i + 2))
            } else if tok_txt == "["
                && tokens.get(i + 1).is_some_and(|tk| tk.tok == Tok::Str)
                && tokens.get(i + 2).is_some_and(|tk| tk.text == "]")
                && tokens.get(i + 3).is_some_and(|tk| tk.text == "=")
            {
                unquote_string(tokens[i + 1].text)
                    .map(|k| (k.to_string(), tokens[i].range.start, i + 4))
            } else {
                None
            };

            if let Some((field_name, field_pos, rhs_start)) = key_match {
                let doc = leading_doc_comment(src, field_pos);
                let is_fn = tokens
                    .get(rhs_start)
                    .is_some_and(|tk| tk.tok == Tok::Keyword && tk.text == "function");
                let (kind, detail, value_type) = if is_fn {
                    let (params, after_params) = parse_param_list(tokens, rhs_start + 1, api_db);
                    let (ret_ty, ret_str, _) =
                        parse_fn_return_type(tokens, src, after_params, idx, api_db);
                    let sig = format!(
                        "({})",
                        params.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(", ")
                    );
                    let base = match &ret_str {
                        Some(r) => format!("{field_name}{sig} -> {r}"),
                        None => format!("{field_name}{sig}"),
                    };
                    (ItemKind::Function, append_doc(base, doc), ret_ty)
                } else if tokens.get(rhs_start).is_some_and(|tk| tk.text == "{") {
                    let sub_key = format!("{owner_key}.{field_name}");
                    let sub_fields = scan_table_literal_fields_rich(
                        src,
                        &tokens[rhs_start..],
                        &sub_key,
                        idx,
                        dom,
                        script_ref,
                        api_db,
                        nested_out,
                    );
                    nested_out.entry(sub_key.clone()).or_default().extend(sub_fields);
                    (
                        ItemKind::Field,
                        append_doc("table".to_string(), doc),
                        Some(InferredType::Table(sub_key)),
                    )
                } else {
                    let rhs_end = find_expr_end(tokens, rhs_start);
                    let vty = eval_chain(&tokens[rhs_start..rhs_end], idx, dom, script_ref, api_db);
                    let base = match &vty {
                        Some(ty) => format!("table field : {}", ty.display_name()),
                        None => "table field".to_string(),
                    };
                    (ItemKind::Field, append_doc(base, doc), vty)
                };

                out.push(TableMember {
                    name: field_name,
                    kind,
                    detail,
                    value_type,
                });

                // Advance past `["..."] =` or `ident =` so `[` doesn't disturb depth.
                i = rhs_start;
                continue;
            }
        }

        match tok_txt {
            "{" | "(" | "[" => depth += 1,
            "}" | ")" | "]" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

// ------------------------------------------------------------------ candidate generation

/// Computes ranked completions for `(src, cursor)`.
pub fn complete(
    src: &str,
    cursor: usize,
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    plugin_items: &[(String, String)],
    cfg: &Cfg,
    manual: bool,
) -> Option<(CompletionSpan, Vec<Item>)> {
    let (span, ctx) = analyze_context(src, cursor, manual)?;
    let api_db = api::get();
    let mut index = build_script_index(src, cursor, dom, script_ref, api_db);
    let mut raw: Vec<Item> = Vec::new();

    match ctx {
        CompletionCtx::Identifier { typed_table_alias } => {
            if let Some(alias) = typed_table_alias {
                if let Some(fields) = index.type_alias_fields.get(&alias) {
                    for (fname, ftype) in fields {
                        let mut item = Item::new(
                            fname.clone(),
                            ItemKind::Field,
                            format!("{alias}.{fname} : {ftype}"),
                        );
                        item.sort_boost = 120;
                        raw.push(item);
                    }
                }
            }
            if !span.prefix.is_empty() || manual || raw.is_empty() {
                gather_identifier_candidates(&index, cursor, plugin_items, &mut raw);
            }
        }
        CompletionCtx::Member {
            op,
            receiver_end,
            op_pos,
        } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            let recv_ty = eval_chain(chain, &mut index, dom, script_ref, api_db);
            if let Some(ty) = recv_ty {
                gather_member_candidates(&ty, op, op_pos, &mut index, dom, api_db, cfg, &mut raw);
            }
            add_plugin_items(plugin_items, &mut raw);
        }
        CompletionCtx::ServiceString => {
            gather_service_candidates(api_db, &mut raw);
        }
        CompletionCtx::CreatableClassString => {
            gather_class_candidates(api_db, true, &mut raw);
        }
        CompletionCtx::ClassString => {
            gather_class_candidates(api_db, false, &mut raw);
        }
        CompletionCtx::BrickColorString => {
            gather_brick_color_candidates(&mut raw);
        }
        CompletionCtx::ChildNameString { receiver_end } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            if let Some(InferredType::DomInstance(r, _)) =
                eval_chain(chain, &mut index, dom, script_ref, api_db)
            {
                gather_dom_child_strings(dom, r, &mut raw);
            }
        }
        CompletionCtx::AttributeNameString { receiver_end } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            if let Some(InferredType::DomInstance(r, _)) =
                eval_chain(chain, &mut index, dom, script_ref, api_db)
            {
                gather_dom_attribute_strings(dom, r, &mut raw);
            }
        }
        CompletionCtx::PropertyNameString { receiver_end } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            if let Some(ty) = eval_chain(chain, &mut index, dom, script_ref, api_db) {
                let class = match ty {
                    InferredType::DomInstance(_, c) | InferredType::Class(c) => Some(c),
                    _ => None,
                };
                if let Some(cls) = class {
                    gather_class_property_strings(&cls, api_db, cfg, &mut raw);
                }
            }
        }
        CompletionCtx::BracketKeyString { receiver_end } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            if let Some(ty) = eval_chain(chain, &mut index, dom, script_ref, api_db) {
                gather_bracket_key_strings(&ty, &mut index, dom, api_db, &mut raw);
            }
        }
        CompletionCtx::RequirePathString { dir_prefix } => {
            gather_require_path_candidates(dom, script_ref, &dir_prefix, &mut raw);
        }
        CompletionCtx::StringUnion {
            inline_options,
            alias_name,
        } => {
            for opt in inline_options {
                let mut item = Item::new(opt, ItemKind::EnumItem, "string literal");
                item.sort_boost = 80;
                raw.push(item);
            }
            if let Some(alias) = alias_name {
                if let Some(opts) = index.string_union_types.get(&alias) {
                    for opt in opts {
                        let mut item = Item::new(opt.clone(), ItemKind::EnumItem, format!("type {alias}"));
                        item.sort_boost = 80;
                        raw.push(item);
                    }
                }
            }
        }
        CompletionCtx::HotComment => {
            gather_hot_comment_candidates(&mut raw);
        }
        CompletionCtx::CallbackArg { receiver_end } => {
            let before = scan_significant(&src[..receiver_end]);
            let chain = extract_trailing_chain(&before);
            let recv_ty = eval_chain(chain, &mut index, dom, script_ref, api_db);
            if let Some(InferredType::Signal(ev_info)) = recv_ty {
                gather_callback_autofill(ev_info.as_ref(), api_db, &mut raw);
            }
            if !span.prefix.is_empty() || manual {
                gather_identifier_candidates(&index, cursor, plugin_items, &mut raw);
            }
        }
        CompletionCtx::TypeAnnotation => {
            gather_type_candidates(&index, api_db, &mut raw);
        }
        CompletionCtx::ModuleTypeAnnotation { module_ident } => {
            if let Some(InferredType::Module(mref, _)) = index.var_types.get(&module_ident).cloned()
            {
                let mut visited = HashSet::new();
                if let Some(exp) =
                    get_or_extract_module_exports(mref, &mut index, dom, api_db, 0, &mut visited)
                {
                    for et in exp.exported_types {
                        let mut item =
                            Item::new(et, ItemKind::Type, format!("export type · {module_ident}"));
                        item.sort_boost = 35;
                        raw.push(item);
                    }
                }
            }
        }
    }

    let items = filter_and_rank(raw, &span.prefix);
    Some((span, items))
}

fn add_plugin_items(plugin_items: &[(String, String)], out: &mut Vec<Item>) {
    for (label, insert) in plugin_items {
        let mut item = Item::new(label.clone(), ItemKind::Plugin, "Plugin");
        item.insert_text = insert.clone();
        out.push(item);
    }
}

fn gather_identifier_candidates(
    index: &ScriptIndex,
    cursor: usize,
    plugin_items: &[(String, String)],
    out: &mut Vec<Item>,
) {
    // 1. Local script identifiers (prioritize those declared before cursor).
    for sym in &index.symbols {
        let mut item = Item::new(sym.name.clone(), sym.kind, sym.detail.clone());
        item.sort_boost = if sym.pos <= cursor { 30 } else { 5 };
        out.push(item);
    }

    // 2. Luau keywords.
    for &kw in LUAU_KEYWORDS {
        out.push(Item::new(kw, ItemKind::Keyword, "keyword"));
    }

    // 3. Luau & Roblox globals.
    for &(name, kind, detail) in LUAU_GLOBALS {
        out.push(Item::new(name, kind, detail));
    }

    // 4. Plugin-provided completions.
    add_plugin_items(plugin_items, out);

    // 5. Active addon Snippet Pack items.
    for snip in crate::addons::active_snippets() {
        let mut item = Item::new(snip.prefix, ItemKind::Snippet, snip.description);
        item.insert_text = snip.body;
        out.push(item);
    }
}

fn member_allowed(security: &str, cfg: &Cfg) -> bool {
    if security == "None" {
        return true;
    }
    cfg.show_plugin_methods && security == "PluginSecurity"
}

fn format_api_method_detail(m: &api::Member, cname: &str) -> String {
    let params = m
        .parameters
        .iter()
        .map(|(n, ty)| format!("{n}: {ty}"))
        .collect::<Vec<_>>()
        .join(", ");
    match &m.return_type {
        Some((_, rname)) if rname != "null" && rname != "void" => {
            format!("({params}) -> {rname} · {cname}")
        }
        _ => format!("({params}) · {cname}"),
    }
}

fn gather_class_members(
    class: &str,
    op: AccessOp,
    op_pos: usize,
    api_db: Option<&Api>,
    cfg: &Cfg,
    out: &mut Vec<Item>,
) {
    let Some(api_db) = api_db else {
        gather_fallback_instance_members(op, op_pos, out);
        return;
    };

    let mut seen: HashSet<&str> = HashSet::new();
    let mut cur = Some(class);
    let mut depth = 0i32;

    while let Some(cname) = cur {
        let Some(cinfo) = api_db.classes.get(cname) else {
            break;
        };
        // Prefer members declared on the concrete class over distant superclasses.
        let class_boost = (20 - depth * 4).max(0);
        for mname in &cinfo.order {
            if !seen.insert(mname.as_str()) {
                continue;
            }
            let Some(m) = cinfo.members.get(mname) else {
                continue;
            };
            if m.hidden || !member_allowed(&m.security, cfg) {
                continue;
            }
            match (op, m.kind) {
                (AccessOp::Dot, ApiKind::Property) => {
                    let mut item =
                        Item::new(mname.clone(), ItemKind::Property, format!("Property · {cname}"));
                    item.deprecated = m.deprecated;
                    item.sort_boost = class_boost;
                    out.push(item);
                }
                (AccessOp::Dot, ApiKind::Event) => {
                    let mut item =
                        Item::new(mname.clone(), ItemKind::Event, format!("Event · {cname}"));
                    item.deprecated = m.deprecated;
                    item.sort_boost = class_boost;
                    out.push(item);
                }
                (AccessOp::Dot, ApiKind::Callback) => {
                    let mut item =
                        Item::new(mname.clone(), ItemKind::Property, format!("Callback · {cname}"));
                    item.deprecated = m.deprecated;
                    item.sort_boost = class_boost;
                    out.push(item);
                }
                (AccessOp::Dot, ApiKind::Function) => {
                    // Studio dot-to-colon method conversion: show methods on `.` and rewrite `.` -> `:`.
                    let mut item = Item::new(
                        mname.clone(),
                        ItemKind::Method,
                        format_api_method_detail(m, cname),
                    );
                    item.insert_text = format!(":{mname}");
                    item.replace_start = Some(op_pos);
                    item.deprecated = m.deprecated;
                    item.sort_boost = class_boost - 12;
                    out.push(item);
                }
                (AccessOp::Colon, ApiKind::Function) => {
                    let mut item = Item::new(
                        mname.clone(),
                        ItemKind::Method,
                        format_api_method_detail(m, cname),
                    );
                    item.deprecated = m.deprecated;
                    item.sort_boost = class_boost;
                    out.push(item);
                }
                _ => continue,
            }
        }
        cur = cinfo.superclass.as_deref();
        depth += 1;
        if depth > 64 {
            break;
        }
    }
}

fn push_table_members_as_items(
    members: &[TableMember],
    op: AccessOp,
    op_pos: usize,
    out: &mut Vec<Item>,
) {
    for m in members {
        match (op, m.kind) {
            (AccessOp::Dot, ItemKind::Method) => {
                // Rewrite `.method` -> `:method` on accept.
                let mut item = Item::new(m.name.clone(), m.kind, m.detail.clone());
                item.insert_text = format!(":{}", m.name);
                item.replace_start = Some(op_pos);
                item.sort_boost = 5;
                out.push(item);
            }
            (AccessOp::Dot, _) => {
                let mut item = Item::new(m.name.clone(), m.kind, m.detail.clone());
                if !is_valid_ident(&m.name) {
                    item.insert_text = format!("[\"{}\"]", escape_luau_string(&m.name));
                    item.replace_start = Some(op_pos);
                    item.sort_boost = 16;
                } else {
                    item.sort_boost = 20;
                }
                out.push(item);
            }
            (AccessOp::Colon, ItemKind::Method | ItemKind::Function) => {
                let mut item = Item::new(m.name.clone(), m.kind, m.detail.clone());
                item.sort_boost = if m.kind == ItemKind::Method { 25 } else { 5 };
                out.push(item);
            }
            _ => {}
        }
    }
}

fn gather_member_candidates(
    ty: &InferredType,
    op: AccessOp,
    op_pos: usize,
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    api_db: Option<&Api>,
    cfg: &Cfg,
    out: &mut Vec<Item>,
) {
    match ty {
        InferredType::DomInstance(r, class) => {
            // DOM children on `.` (valid identifiers directly; non-identifiers rewrite `.` -> `["..."]`).
            if op == AccessOp::Dot {
                if let Some(dom) = dom {
                    if let Some(inst) = dom.get_by_ref(*r) {
                        for &cr in inst.children() {
                            if let Some(child) = dom.get_by_ref(cr) {
                                let is_svc = class == "DataModel"
                                    && is_service_class(child.class.as_str(), api_db);
                                let mut item = Item::new(
                                    child.name.clone(),
                                    if is_svc {
                                        ItemKind::Service
                                    } else {
                                        ItemKind::Instance
                                    },
                                    format!("Child · {}", child.class),
                                );
                                if is_valid_ident(&child.name) {
                                    item.sort_boost = 28;
                                } else {
                                    item.insert_text =
                                        format!("[\"{}\"]", escape_luau_string(&child.name));
                                    item.replace_start = Some(op_pos);
                                    item.sort_boost = 24;
                                }
                                out.push(item);
                            }
                        }
                    }
                }
                if class == "DataModel" {
                    gather_service_candidates(api_db, out);
                }
            }
            gather_class_members(class, op, op_pos, api_db, cfg, out);
        }
        InferredType::Class(class) => {
            if op == AccessOp::Dot && class == "DataModel" {
                gather_service_candidates(api_db, out);
            }
            gather_class_members(class, op, op_pos, api_db, cfg, out);
        }
        InferredType::Signal(_) => {
            for &(name, detail) in SIGNAL_METHODS {
                let mut item = Item::new(name, ItemKind::Method, detail);
                if op == AccessOp::Dot {
                    item.insert_text = format!(":{name}");
                    item.replace_start = Some(op_pos);
                }
                out.push(item);
            }
        }
        InferredType::Library(lib) => {
            if op == AccessOp::Dot {
                for &(name, kind, detail) in library_members(lib) {
                    out.push(Item::new(name, kind, detail));
                }
            }
        }
        InferredType::Datatype(dt) => match op {
            AccessOp::Dot => {
                for &(name, detail) in datatype_properties(dt) {
                    out.push(Item::new(name, ItemKind::Property, detail));
                }
                for &(name, detail) in datatype_methods(dt) {
                    let mut item = Item::new(name, ItemKind::Method, detail);
                    item.insert_text = format!(":{name}");
                    item.replace_start = Some(op_pos);
                    item.sort_boost = -10;
                    out.push(item);
                }
            }
            AccessOp::Colon => {
                for &(name, detail) in datatype_methods(dt) {
                    out.push(Item::new(name, ItemKind::Method, detail));
                }
            }
        },
        InferredType::EnumRoot => match op {
            AccessOp::Dot => {
                if let Some(api_db) = api_db {
                    for ename in api_db.enums.keys() {
                        out.push(Item::new(ename.clone(), ItemKind::Enum, "Enum"));
                    }
                } else {
                    for &ename in FALLBACK_ENUMS {
                        out.push(Item::new(ename, ItemKind::Enum, "Enum"));
                    }
                }
            }
            AccessOp::Colon => {
                out.push(Item::new("GetEnums", ItemKind::Method, "Method · Enums"));
            }
        },
        InferredType::EnumType(ename) => match op {
            AccessOp::Dot => {
                if let Some(api_db) = api_db {
                    if let Some(items) = api_db.enums.get(ename) {
                        for (iname, val) in items {
                            out.push(Item::new(
                                iname.clone(),
                                ItemKind::EnumItem,
                                format!("Enum.{ename} ({val})"),
                            ));
                        }
                    }
                }
            }
            AccessOp::Colon => {
                for &(m, d) in &[
                    ("GetEnumItems", "Method · Enum"),
                    ("FromName", "Method · Enum"),
                    ("FromValue", "Method · Enum"),
                ] {
                    out.push(Item::new(m, ItemKind::Method, d));
                }
            }
        },
        InferredType::Table(tname) => {
            let members = collect_table_members_with_parents(index, tname);
            push_table_members_as_items(&members, op, op_pos, out);
        }
        InferredType::Module(mref, sub) => {
            let mut visited = HashSet::new();
            if let Some(exp) =
                get_or_extract_module_exports(*mref, index, dom, api_db, 0, &mut visited)
            {
                if sub.is_none() {
                    if let Some(direct) = exp.direct_type {
                        gather_member_candidates(&direct, op, op_pos, index, dom, api_db, cfg, out);
                        return;
                    }
                }
                let list = match sub {
                    Some(sk) => exp.nested_tables.get(sk).map(Vec::as_slice).unwrap_or(&[]),
                    None => exp.members.as_slice(),
                };
                push_table_members_as_items(list, op, op_pos, out);
            }
        }
        InferredType::Array(_) => {}
    }
}

fn all_brick_color_names() -> &'static [String] {
    static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        for n in 1u16..=1032 {
            if let Some(bc) = BrickColor::from_number(n) {
                let s = bc.to_string();
                if seen.insert(s.clone()) {
                    names.push(s);
                }
            }
        }
        names
    });
    &NAMES
}

fn gather_brick_color_candidates(out: &mut Vec<Item>) {
    for name in all_brick_color_names() {
        out.push(Item::new(name.clone(), ItemKind::EnumItem, "BrickColor"));
    }
}

fn gather_dom_child_strings(dom: Option<&WeakDom>, parent: Ref, out: &mut Vec<Item>) {
    let Some(dom) = dom else { return };
    let Some(inst) = dom.get_by_ref(parent) else {
        return;
    };
    for &cr in inst.children() {
        if let Some(child) = dom.get_by_ref(cr) {
            let mut item = Item::new(
                child.name.clone(),
                ItemKind::Instance,
                format!("Child · {}", child.class),
            );
            item.sort_boost = 30;
            out.push(item);
        }
    }
}

fn gather_dom_attribute_strings(dom: Option<&WeakDom>, target: Ref, out: &mut Vec<Item>) {
    let Some(dom) = dom else { return };
    let Some(inst) = dom.get_by_ref(target) else {
        return;
    };
    let Some(Variant::Attributes(attrs)) = inst.properties.get(&ustr("Attributes")) else {
        return;
    };
    for (key, val) in attrs.iter() {
        let mut item = Item::new(
            key.clone(),
            ItemKind::Property,
            format!("Attribute · {:?}", val.ty()),
        );
        item.sort_boost = 30;
        out.push(item);
    }
}

fn gather_class_property_strings(
    class: &str,
    api_db: Option<&Api>,
    cfg: &Cfg,
    out: &mut Vec<Item>,
) {
    let Some(api_db) = api_db else {
        for &p in &["Name", "Parent", "ClassName", "Archivable"] {
            out.push(Item::new(p, ItemKind::Property, "Property · Instance"));
        }
        return;
    };
    let mut seen: HashSet<&str> = HashSet::new();
    let mut cur = Some(class);
    let mut depth = 0i32;
    while let Some(cname) = cur {
        let Some(cinfo) = api_db.classes.get(cname) else {
            break;
        };
        let class_boost = (20 - depth * 4).max(0);
        for mname in &cinfo.order {
            if !seen.insert(mname.as_str()) {
                continue;
            }
            let Some(m) = cinfo.members.get(mname) else {
                continue;
            };
            if m.kind != ApiKind::Property || m.hidden || !member_allowed(&m.security, cfg) {
                continue;
            }
            let mut item =
                Item::new(mname.clone(), ItemKind::Property, format!("Property · {cname}"));
            item.deprecated = m.deprecated;
            item.sort_boost = class_boost;
            out.push(item);
        }
        cur = cinfo.superclass.as_deref();
        depth += 1;
        if depth > 64 {
            break;
        }
    }
}

fn gather_bracket_key_strings(
    ty: &InferredType,
    index: &mut ScriptIndex,
    dom: Option<&WeakDom>,
    api_db: Option<&Api>,
    out: &mut Vec<Item>,
) {
    match ty {
        InferredType::DomInstance(r, _) => {
            gather_dom_child_strings(dom, *r, out);
        }
        InferredType::Table(tname) => {
            for m in collect_table_members_with_parents(index, tname) {
                let mut item = Item::new(m.name, m.kind, m.detail);
                item.sort_boost = 25;
                out.push(item);
            }
        }
        InferredType::Module(mref, sub) => {
            let mut visited = HashSet::new();
            if let Some(exp) =
                get_or_extract_module_exports(*mref, index, dom, api_db, 0, &mut visited)
            {
                let list = match sub {
                    Some(sk) => exp.nested_tables.get(sk).map(Vec::as_slice).unwrap_or(&[]),
                    None => exp.members.as_slice(),
                };
                for m in list {
                    let mut item = Item::new(m.name.clone(), m.kind, m.detail.clone());
                    item.sort_boost = 25;
                    out.push(item);
                }
            }
        }
        _ => {}
    }
}

fn gather_require_path_candidates(
    dom: Option<&WeakDom>,
    script_ref: Option<Ref>,
    dir_prefix: &str,
    out: &mut Vec<Item>,
) {
    let (Some(dom), Some(sref)) = (dom, script_ref) else {
        return;
    };
    let Some(script_inst) = dom.get_by_ref(sref) else {
        return;
    };

    if dir_prefix.is_empty() {
        // Suggest prefixes and direct sibling modules/folders.
        let mut dot_slash = Item::new("./", ItemKind::Instance, "Current parent directory");
        dot_slash.sort_boost = 35;
        out.push(dot_slash);

        if let Some(parent) = dom.get_by_ref(script_inst.parent()) {
            if !parent.parent().is_none() {
                let mut up = Item::new("../", ItemKind::Instance, "Parent directory");
                up.sort_boost = 30;
                out.push(up);
            }
            for &cr in parent.children() {
                if cr == sref {
                    continue;
                }
                if let Some(child) = dom.get_by_ref(cr) {
                    let is_mod = child.class.as_str() == "ModuleScript";
                    let has_children = !child.children().is_empty();
                    if is_mod || has_children || child.class.as_str() == "Folder" {
                        let label = format!("./{}", child.name);
                        let mut item = Item::new(
                            label,
                            ItemKind::Instance,
                            format!("Require · {}", child.class),
                        );
                        item.sort_boost = if is_mod { 40 } else { 25 };
                        out.push(item);
                    }
                }
            }
        }
        if !script_inst.children().is_empty() {
            let mut self_item = Item::new("@self/", ItemKind::Instance, "Children of this script");
            self_item.sort_boost = 32;
            out.push(self_item);
        }
        return;
    }

    // Resolve `dir_prefix` (e.g. `./`, `../`, `./Modules/`, `@self/`) to a container Ref.
    let container_ref = if dir_prefix == "./" {
        script_inst.parent()
    } else if dir_prefix == "@self/" {
        sref
    } else {
        let trimmed = dir_prefix.trim_end_matches('/');
        let Some(r) = resolve_string_require_ref(dom, sref, trimmed) else {
            return;
        };
        r
    };

    let Some(container) = dom.get_by_ref(container_ref) else {
        return;
    };
    if !container.parent().is_none() && (dir_prefix == "./" || dir_prefix.starts_with("../")) {
        let mut up = Item::new("../", ItemKind::Instance, "Parent directory");
        up.sort_boost = 10;
        out.push(up);
    }
    for &cr in container.children() {
        if cr == sref {
            continue;
        }
        if let Some(child) = dom.get_by_ref(cr) {
            let is_mod = child.class.as_str() == "ModuleScript";
            let has_children = !child.children().is_empty();
            if is_mod || has_children || child.class.as_str() == "Folder" {
                let mut item = Item::new(
                    child.name.clone(),
                    ItemKind::Instance,
                    format!("Require · {}", child.class),
                );
                item.sort_boost = if is_mod { 40 } else { 25 };
                out.push(item);
            }
        }
    }
}

fn gather_hot_comment_candidates(out: &mut Vec<Item>) {
    for &(label, detail) in &[
        ("strict", "Enable strict Luau type checking"),
        ("nonstrict", "Enable non-strict Luau type checking"),
        ("nocheck", "Disable Luau type checking"),
        ("native", "Enable native Luau code generation"),
        ("optimize 0", "Disable Luau optimizations"),
        ("optimize 1", "Enable baseline Luau optimizations"),
        ("optimize 2", "Enable full Luau optimizations"),
    ] {
        let mut item = Item::new(label, ItemKind::Keyword, detail);
        item.sort_boost = 50;
        out.push(item);
    }
}

fn gather_callback_autofill(
    ev_info: Option<&(String, String)>,
    api_db: Option<&Api>,
    out: &mut Vec<Item>,
) {
    let params: Vec<(String, String)> = ev_info
        .and_then(|(cls, ev)| api_db?.lookup(cls, ev))
        .map(|(_, m)| m.parameters.clone())
        .unwrap_or_default();

    let params_typed = params
        .iter()
        .map(|(n, ty)| {
            if ty.is_empty() || ty == "Variant" {
                n.clone()
            } else {
                format!("{n}: {ty}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");

    let label = format!("function({params_typed})");
    let detail = match ev_info {
        Some((cls, ev)) => format!("Callback · {cls}.{ev}"),
        None => "Anonymous function callback".to_string(),
    };
    let mut item = Item::new(label, ItemKind::Snippet, detail);
    item.insert_text = format!("function({params_typed})\n\t$0\nend");
    item.sort_boost = 500;
    out.push(item);
}

fn gather_service_candidates(api_db: Option<&Api>, out: &mut Vec<Item>) {
    if let Some(api_db) = api_db {
        for cname in &api_db.class_order {
            if api_db.classes.get(cname).is_some_and(|c| c.service) {
                let mut item = Item::new(cname.clone(), ItemKind::Service, "Service");
                if COMMON_SERVICES.contains(&cname.as_str()) {
                    item.sort_boost = 24;
                }
                out.push(item);
            }
        }
    } else {
        for &svc in COMMON_SERVICES {
            let mut item = Item::new(svc, ItemKind::Service, "Service");
            item.sort_boost = 24;
            out.push(item);
        }
    }
}

fn gather_class_candidates(api_db: Option<&Api>, creatable_only: bool, out: &mut Vec<Item>) {
    if let Some(api_db) = api_db {
        for cname in &api_db.class_order {
            let Some(cinfo) = api_db.classes.get(cname) else {
                continue;
            };
            if creatable_only && !cinfo.creatable {
                continue;
            }
            let mut item = Item::new(
                cname.clone(),
                if cinfo.service {
                    ItemKind::Service
                } else {
                    ItemKind::Class
                },
                if cinfo.service { "Service" } else { "Class" },
            );
            if COMMON_CLASSES.contains(&cname.as_str()) {
                item.sort_boost = 20;
            }
            out.push(item);
        }
    } else {
        for &cls in COMMON_CLASSES {
            out.push(Item::new(cls, ItemKind::Class, "Class"));
        }
    }
}

fn gather_type_candidates(index: &ScriptIndex, api_db: Option<&Api>, out: &mut Vec<Item>) {
    for &t in LUAU_PRIMITIVE_TYPES {
        let mut item = Item::new(t, ItemKind::Type, "primitive type");
        item.sort_boost = 25;
        out.push(item);
    }
    for alias in &index.type_aliases {
        let mut item = Item::new(alias.clone(), ItemKind::Type, "type alias");
        item.sort_boost = 30;
        out.push(item);
    }
    for &dt in KNOWN_DATATYPES {
        let mut item = Item::new(dt, ItemKind::Class, "Datatype");
        item.sort_boost = 18;
        out.push(item);
    }
    out.push(Item::new("RBXScriptSignal", ItemKind::Class, "Datatype"));
    gather_class_candidates(api_db, false, out);
}

fn is_valid_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_ident_start(b[0]) && b.iter().all(|&c| is_ident_byte(c))
}

// ------------------------------------------------------------------ filtering & ranking

/// Fuzzy & prefix match scorer. Returns `None` if `prefix` does not match `label`.
pub fn match_score(label: &str, prefix: &str) -> Option<i32> {
    if prefix.is_empty() {
        return Some(0);
    }
    if label == prefix {
        return Some(10_000);
    }
    if label.starts_with(prefix) {
        let len_pen = (label.len() as i32).min(200);
        return Some(8_500 - len_pen);
    }
    let lb = label.as_bytes();
    let pb = prefix.as_bytes();
    if lb.len() >= pb.len() && lb[..pb.len()].eq_ignore_ascii_case(pb) {
        let len_pen = (label.len() as i32).min(200);
        return Some(6_500 - len_pen);
    }

    // Subsequence match with camelCase / `_` boundary and consecutive bonuses.
    let mut pi = 0usize;
    let mut score = 2_000i32;
    let mut prev_match: Option<usize> = None;

    for (li, &ch) in lb.iter().enumerate() {
        if pi >= pb.len() {
            break;
        }
        if ch.eq_ignore_ascii_case(&pb[pi]) {
            if li == 0 {
                score += 400;
            }
            let is_boundary = li == 0
                || lb[li - 1] == b'_'
                || (ch.is_ascii_uppercase() && lb[li - 1].is_ascii_lowercase());
            if is_boundary {
                score += 300;
            }
            if let Some(pm) = prev_match {
                if li == pm + 1 {
                    score += 220;
                } else {
                    score -= ((li - pm) as i32).min(40) * 5;
                }
            }
            if ch == pb[pi] {
                score += 20;
            }
            prev_match = Some(li);
            pi += 1;
        }
    }

    if pi < pb.len() {
        return None;
    }
    score -= (label.len() as i32).min(200) * 2;
    Some(score)
}

fn filter_and_rank(raw: Vec<Item>, prefix: &str) -> Vec<Item> {
    // Deduplicate by label, keeping the best-scoring entry.
    let mut best: HashMap<String, (i32, Item)> = HashMap::with_capacity(raw.len());
    for item in raw {
        let Some(base) = match_score(&item.label, prefix) else {
            continue;
        };
        // Penalize deprecated Roblox aliases (e.g. `getChildren`, `findFirstChild`,
        // `clone`, `destroy`) strongly enough that canonical PascalCase methods
        // always rank first even when the user types in lowercase.
        let dep_pen = if item.deprecated { -3_500 } else { 0 };
        let total = base + item.kind.base_priority() + item.sort_boost + dep_pen;
        match best.get(&item.label) {
            Some((prev, _)) if *prev >= total => {}
            _ => {
                best.insert(item.label.clone(), (total, item));
            }
        }
    }

    let mut ranked: Vec<(i32, Item)> = best.into_values().collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.label.to_ascii_lowercase().cmp(&b.1.label.to_ascii_lowercase()))
            .then_with(|| a.1.label.cmp(&b.1.label))
    });
    ranked.truncate(MAX_ITEMS);
    ranked.into_iter().map(|(_, item)| item).collect()
}

// ------------------------------------------------------------------ applying completions

fn is_zero_arg_callable(name: &str, detail: &str) -> bool {
    let sig_part = detail
        .split("->")
        .next()
        .and_then(|s| s.split('→').next())
        .unwrap_or("");
    if sig_part.contains("()") {
        return true;
    }
    matches!(
        name,
        "GetChildren"
            | "GetDescendants"
            | "Clone"
            | "Destroy"
            | "ClearAllChildren"
            | "GetFullName"
            | "GetPlayers"
            | "GetAttributes"
            | "GetTags"
            | "GetPivot"
            | "GetExtentsSize"
            | "GetMass"
            | "GetMouse"
            | "IsServer"
            | "IsClient"
            | "IsStudio"
            | "IsRunning"
            | "Play"
            | "Stop"
            | "Pause"
            | "Cancel"
            | "Disconnect"
            | "tick"
            | "clock"
            | "time"
    )
}

/// Applies `item` at `span` in `text`, returning `((sel_start, sel_end), optional_snippet_session)`.
pub fn apply_completion_with_snippet(
    text: &mut String,
    span: &CompletionSpan,
    item: &Item,
    key: AcceptKey,
    behavior: AcceptBehavior,
    indent_unit: &str,
) -> ((usize, usize), Option<super::snippets::SnippetSession>) {
    let replace_start = item
        .replace_start
        .unwrap_or(span.replace_start)
        .min(text.len());
    let replace_end = if behavior.should_replace_word(key) {
        span.word_end.min(text.len())
    } else {
        span.cursor.min(text.len())
    }
    .max(replace_start);

    if item.kind == ItemKind::Snippet {
        let line_start = text[..replace_start]
            .rfind('\n')
            .map_or(0, |p| p + 1);
        let base_indent: String = text[line_start..replace_start]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let (expanded, sel, session) = super::snippets::expand_snippet(
            &item.insert_text,
            &base_indent,
            indent_unit,
            replace_start,
        );
        text.replace_range(replace_start..replace_end, &expanded);
        return (sel, session);
    }

    let after_next = text[replace_end..].chars().next();
    let auto_parens = matches!(item.kind, ItemKind::Function | ItemKind::Method)
        && !item.insert_text.contains('(')
        && !matches!(after_next, Some('(' | '"' | '\'' | '{'));
    let pos = if auto_parens {
        let mut ins = String::with_capacity(item.insert_text.len() + 2);
        ins.push_str(&item.insert_text);
        ins.push_str("()");
        text.replace_range(replace_start..replace_end, &ins);
        if is_zero_arg_callable(&item.label, &item.detail) {
            replace_start + ins.len()
        } else {
            replace_start + item.insert_text.len() + 1
        }
    } else {
        text.replace_range(replace_start..replace_end, &item.insert_text);
        replace_start + item.insert_text.len()
    };
    ((pos, pos), None)
}

/// Applies `item` at `span` in `text`, returning the new caret byte offset.
#[allow(dead_code)]
pub fn apply_completion(
    text: &mut String,
    span: &CompletionSpan,
    item: &Item,
    key: AcceptKey,
    behavior: AcceptBehavior,
) -> usize {
    apply_completion_with_snippet(text, span, item, key, behavior, "\t").0 .1
}

// ------------------------------------------------------------------ egui integration

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Navigated,
    Dismissed,
    ManualTrigger,
    Accepted,
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn push_undo_snapshot(state: &mut egui::text_edit::TextEditState, text: &str) {
    let Some(range) = state.cursor.char_range() else {
        return;
    };
    let mut undoer = state.undoer();
    undoer.add_undo(&(range, text.to_owned()));
    state.set_undoer(undoer);
}

/// Applies the item at `idx` in `ac` to `text`, updating `egui::TextEditState`
/// (cursor + undoer), starting any snippet tabstop session, and dismissing the popup.
pub fn accept_index(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &mut String,
    ac: &mut State,
    idx: usize,
    key: AcceptKey,
    cfg: &Cfg,
    indent_unit: &str,
    active_snippet: &mut Option<super::snippets::SnippetSession>,
) -> bool {
    let Some(item) = ac.items.get(idx).cloned() else {
        return false;
    };
    let Some(span) = ac.span.clone() else {
        return false;
    };
    if let Some(mut te_state) = egui::TextEdit::load_state(ctx, editor_id) {
        push_undo_snapshot(&mut te_state, text);
        let ((sel_a, sel_b), sess) =
            apply_completion_with_snippet(text, &span, &item, key, cfg.acceptance, indent_unit);
        let ca = CCursor::new(char_of(text, sel_a));
        let cb = CCursor::new(char_of(text, sel_b));
        let cr = if sel_a == sel_b {
            CCursorRange::one(ca)
        } else {
            CCursorRange::two(ca, cb)
        };
        te_state.cursor.set_char_range(Some(cr));
        te_state.store(ctx, editor_id);
        *active_snippet = sess;
    } else {
        let (_, sess) =
            apply_completion_with_snippet(text, &span, &item, key, cfg.acceptance, indent_unit);
        *active_snippet = sess;
    }
    ac.dismiss();
    true
}

/// Handles autocomplete keyboard shortcuts ahead of `indent`, `pairs`, and
/// `egui::TextEdit`:
/// - `Ctrl+Space` triggers completion manually (when `cfg.enabled`).
/// - When popup is open: `Up`, `Down`, `PageUp`, `PageDown`, `Escape`, `Tab`, `Enter`.
pub fn handle_keys(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &mut String,
    ac: &mut State,
    cfg: &Cfg,
    indent_unit: &str,
    active_snippet: &mut Option<super::snippets::SnippetSession>,
) -> KeyAction {
    if !cfg.enabled {
        if ac.open {
            ac.dismiss();
        }
        return KeyAction::None;
    }

    let mut action = KeyAction::None;
    let mut accept_key: Option<AcceptKey> = None;
    let popup_active = ac.open && !ac.items.is_empty();

    ctx.input_mut(|input| {
        let mut keep = Vec::with_capacity(input.events.len());
        let mut drop_next_space_text = false;
        let mut drop_next_newline_text = false;

        for ev in std::mem::take(&mut input.events) {
            if drop_next_space_text {
                if let Event::Text(ref t) = ev {
                    if t == " " {
                        drop_next_space_text = false;
                        continue;
                    }
                }
                drop_next_space_text = false;
            }
            if drop_next_newline_text {
                if let Event::Text(ref t) = ev {
                    if t == "\n" || t == "\r" {
                        drop_next_newline_text = false;
                        continue;
                    }
                }
                drop_next_newline_text = false;
            }

            match &ev {
                // Manual trigger: Ctrl+Space.
                Event::Key {
                    key: Key::Space,
                    pressed: true,
                    modifiers: m,
                    ..
                } if (m.ctrl || m.mac_cmd) && !m.alt => {
                    action = KeyAction::ManualTrigger;
                    drop_next_space_text = true;
                    continue;
                }
                // Popup navigation & acceptance.
                Event::Key {
                    key: Key::ArrowDown,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.command => {
                    ac.selected = (ac.selected + 1) % ac.items.len();
                    ac.scroll_to_selected = true;
                    action = KeyAction::Navigated;
                    continue;
                }
                Event::Key {
                    key: Key::ArrowUp,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.command => {
                    ac.selected = if ac.selected == 0 {
                        ac.items.len() - 1
                    } else {
                        ac.selected - 1
                    };
                    ac.scroll_to_selected = true;
                    action = KeyAction::Navigated;
                    continue;
                }
                Event::Key {
                    key: Key::PageDown,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.command => {
                    ac.selected = (ac.selected + 8).min(ac.items.len() - 1);
                    ac.scroll_to_selected = true;
                    action = KeyAction::Navigated;
                    continue;
                }
                Event::Key {
                    key: Key::PageUp,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.command => {
                    ac.selected = ac.selected.saturating_sub(8);
                    ac.scroll_to_selected = true;
                    action = KeyAction::Navigated;
                    continue;
                }
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } if popup_active => {
                    action = KeyAction::Dismissed;
                    continue;
                }
                Event::Key {
                    key: Key::Tab,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.shift && !m.command => {
                    accept_key = Some(AcceptKey::Tab);
                    continue;
                }
                Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    modifiers: m,
                    ..
                } if popup_active && !m.ctrl && !m.alt && !m.shift && !m.command => {
                    accept_key = Some(AcceptKey::Enter);
                    drop_next_newline_text = true;
                    continue;
                }
                _ => keep.push(ev),
            }
        }
        input.events = keep;
    });

    if action == KeyAction::Dismissed {
        ac.dismiss();
        return KeyAction::Dismissed;
    }

    if let Some(key) = accept_key {
        let idx = ac.selected;
        if accept_index(ctx, editor_id, text, ac, idx, key, cfg, indent_unit, active_snippet) {
            return KeyAction::Accepted;
        }
    }

    action
}

/// Paints a muted inline ghost-text suffix right after the caret when the
/// selected completion extends the typed prefix at the end of a line.
pub fn paint_inline_ghost(
    painter: &egui::Painter,
    text: &str,
    caret_rect: Rect,
    ac: &State,
    font: &FontId,
    colors: &ThemeColors,
) {
    if !ac.open {
        return;
    }
    let (Some(item), Some(span)) = (ac.selected_item(), &ac.span) else {
        return;
    };
    if item.kind == ItemKind::Snippet || item.replace_start.is_some() {
        return;
    }
    if span.prefix.is_empty() || span.cursor > text.len() {
        return;
    }
    // Only draw inline ghost text when at end of line so we never overlap text.
    let rest = &text[span.cursor..];
    if !rest.is_empty() && !rest.starts_with('\n') && !rest.starts_with('\r') {
        return;
    }
    let ins = &item.insert_text;
    if ins.len() <= span.prefix.len() {
        return;
    }
    if !ins.as_bytes()[..span.prefix.len()].eq_ignore_ascii_case(span.prefix.as_bytes()) {
        return;
    }
    let suffix = &ins[span.prefix.len()..];
    painter.text(
        caret_rect.left_top(),
        egui::Align2::LEFT_TOP,
        suffix,
        font.clone(),
        colors.secondary_text.gamma_multiply(0.85),
    );
}

/// Renders the floating autocomplete popup anchored at `caret_rect`.
/// Returns `Some(clicked_index)` if the user clicked an item.
pub fn show_popup(
    ctx: &egui::Context,
    editor_id: egui::Id,
    caret_rect: Option<Rect>,
    ac: &mut State,
    font: &FontId,
    colors: &ThemeColors,
) -> Option<usize> {
    if !ac.open || ac.items.is_empty() {
        ac.popup_rect = None;
        return None;
    }
    if let Some(r) = caret_rect {
        ac.anchor_rect = Some(r);
    }
    let anchor = ac.anchor_rect?;
    let screen = ctx.content_rect();
    let ime_h = crate::android_bridge::ime_height_for(ctx);
    let visible_bottom = (screen.bottom() - ime_h - 4.0).max(screen.top() + 56.0);
    let avail_h = (visible_bottom - screen.top() - 8.0).max(POPUP_ROW_H + 6.0);
    let max_rows_for_screen = ((avail_h - 6.0) / POPUP_ROW_H).floor().max(1.0) as usize;
    let visible_rows = ac
        .items
        .len()
        .min(POPUP_MAX_VISIBLE_ROWS)
        .min(max_rows_for_screen);
    let content_h = visible_rows as f32 * POPUP_ROW_H + 6.0;
    let popup_w = POPUP_WIDTH.min((screen.width() - 16.0).max(160.0));

    let mut pos = Pos2::new(anchor.left(), anchor.bottom() + 2.0);
    if pos.y + content_h > visible_bottom {
        if anchor.top() - content_h - 2.0 >= screen.top() + 4.0 {
            pos.y = anchor.top() - content_h - 2.0;
        } else {
            // Tiny landscape viewport above mobile keyboard: keep entirely visible
            // above the keyboard and nudge horizontally clear of the caret if possible.
            pos.y = (visible_bottom - content_h).max(screen.top() + 4.0);
            if anchor.right() + 12.0 + popup_w <= screen.right() - 4.0 {
                pos.x = anchor.right() + 12.0;
            }
        }
    }
    pos.x = pos.x.clamp(screen.left() + 4.0, (screen.right() - popup_w - 4.0).max(screen.left() + 4.0));

    let mut clicked: Option<usize> = None;
    let popup_id = editor_id.with("autocomplete_popup");
    let detail_font = FontId::proportional((font.size - 1.5).max(10.0));
    let badge_font = FontId::monospace((font.size - 2.0).max(9.5));

    let area_resp = egui::Area::new(popup_id)
        .order(egui::Order::Tooltip)
        .fixed_pos(pos)
        .interactable(true)
        .show(ctx, |ui| {
            let frame = egui::Frame::NONE
                .fill(colors.menu_bg)
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(3, 3))
                .shadow(egui::Shadow {
                    offset: [0, 3],
                    blur: 10,
                    spread: 0,
                    color: Color32::from_black_alpha(110),
                });
            frame.show(ui, |ui| {
                ui.set_width(popup_w - 6.0);
                egui::ScrollArea::vertical()
                    .id_salt(popup_id.with("scroll"))
                    .max_height(visible_rows as f32 * POPUP_ROW_H)
                    .auto_shrink([false, true])
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;
                        let scroll_sel = ac.scroll_to_selected;
                        ac.scroll_to_selected = false;

                        for (idx, item) in ac.items.iter().enumerate() {
                            let is_sel = idx == ac.selected;
                            let (row_rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), POPUP_ROW_H),
                                Sense::click(),
                            );
                            if is_sel && scroll_sel {
                                ui.scroll_to_rect(row_rect, None);
                            }
                            let p = ui.painter();
                            if is_sel {
                                p.rect_filled(row_rect, 2.0, colors.selected_bg);
                            } else if resp.hovered() {
                                p.rect_filled(row_rect, 2.0, colors.selected_bg.gamma_multiply(0.35));
                            }

                            // Kind badge pill.
                            let badge_rect = Rect::from_min_size(
                                Pos2::new(row_rect.left() + 4.0, row_rect.center().y - 8.0),
                                Vec2::new(22.0, 16.0),
                            );
                            let badge_color = colors.kind_color(item.kind);
                            p.rect_filled(
                                badge_rect,
                                3.0,
                                badge_color.gamma_multiply(if is_sel { 0.35 } else { 0.2 }),
                            );
                            p.text(
                                badge_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                item.kind.badge(),
                                badge_font.clone(),
                                badge_color,
                            );

                            // Primary label.
                            let text_color = if is_sel {
                                colors.selected_text
                            } else if item.deprecated {
                                colors.secondary_text
                            } else {
                                colors.primary_text
                            };
                            let label_x = badge_rect.right() + 6.0;
                            p.text(
                                Pos2::new(label_x, row_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                &item.label,
                                font.clone(),
                                text_color,
                            );

                            // Secondary detail (right-aligned).
                            if !item.detail.is_empty() {
                                let detail_color = if is_sel {
                                    colors.selected_text.gamma_multiply(0.75)
                                } else {
                                    colors.secondary_text
                                };
                                p.text(
                                    Pos2::new(row_rect.right() - 6.0, row_rect.center().y),
                                    egui::Align2::RIGHT_CENTER,
                                    &item.detail,
                                    detail_font.clone(),
                                    detail_color,
                                );
                            }

                            if resp.clicked() {
                                clicked = Some(idx);
                            }
                        }
                    });
            });
        });

    ac.popup_rect = Some(area_resp.response.rect);
    clicked
}

// ------------------------------------------------------------------ static catalogs

const LUAU_KEYWORDS: &[&str] = &[
    "and", "break", "const", "continue", "do", "else", "elseif", "end", "export", "false", "for",
    "function", "if", "in", "local", "nil", "not", "or", "repeat", "return", "then", "true",
    "type", "until", "while",
];

const LUAU_PRIMITIVE_TYPES: &[&str] = &[
    "number", "string", "boolean", "nil", "any", "unknown", "never", "thread", "buffer", "vector", "table",
];

const LUAU_GLOBALS: &[(&str, ItemKind, &str)] = &[
    // Core Roblox globals
    ("game", ItemKind::Global, "DataModel"),
    ("workspace", ItemKind::Global, "Workspace"),
    ("Workspace", ItemKind::Global, "Workspace"),
    ("script", ItemKind::Global, "LuaSourceContainer"),
    ("Enum", ItemKind::Enum, "Enums"),
    // Standard libraries
    ("task", ItemKind::Global, "library"),
    ("math", ItemKind::Global, "library"),
    ("string", ItemKind::Global, "library"),
    ("table", ItemKind::Global, "library"),
    ("buffer", ItemKind::Global, "library"),
    ("vector", ItemKind::Global, "library"),
    ("bit32", ItemKind::Global, "library"),
    ("utf8", ItemKind::Global, "library"),
    ("os", ItemKind::Global, "library"),
    ("debug", ItemKind::Global, "library"),
    ("coroutine", ItemKind::Global, "library"),
    // Roblox datatypes / constructors
    ("Instance", ItemKind::Class, "constructor"),
    ("Vector3", ItemKind::Class, "Datatype"),
    ("Vector2", ItemKind::Class, "Datatype"),
    ("CFrame", ItemKind::Class, "Datatype"),
    ("Color3", ItemKind::Class, "Datatype"),
    ("UDim", ItemKind::Class, "Datatype"),
    ("UDim2", ItemKind::Class, "Datatype"),
    ("BrickColor", ItemKind::Class, "Datatype"),
    ("TweenInfo", ItemKind::Class, "Datatype"),
    ("NumberSequence", ItemKind::Class, "Datatype"),
    ("ColorSequence", ItemKind::Class, "Datatype"),
    ("NumberRange", ItemKind::Class, "Datatype"),
    ("Ray", ItemKind::Class, "Datatype"),
    ("Rect", ItemKind::Class, "Datatype"),
    ("RaycastParams", ItemKind::Class, "Datatype"),
    ("OverlapParams", ItemKind::Class, "Datatype"),
    ("Random", ItemKind::Class, "Datatype"),
    ("DateTime", ItemKind::Class, "Datatype"),
    ("Font", ItemKind::Class, "Datatype"),
    ("Region3", ItemKind::Class, "Datatype"),
    ("PhysicalProperties", ItemKind::Class, "Datatype"),
    ("Axes", ItemKind::Class, "Datatype"),
    ("Faces", ItemKind::Class, "Datatype"),
    ("PathWaypoint", ItemKind::Class, "Datatype"),
    ("NumberSequenceKeypoint", ItemKind::Class, "Datatype"),
    ("ColorSequenceKeypoint", ItemKind::Class, "Datatype"),
    // Built-in functions
    ("print", ItemKind::Function, "global function"),
    ("warn", ItemKind::Function, "global function"),
    ("error", ItemKind::Function, "global function"),
    ("typeof", ItemKind::Function, "global function"),
    ("pcall", ItemKind::Function, "global function"),
    ("xpcall", ItemKind::Function, "global function"),
    ("pairs", ItemKind::Function, "global function"),
    ("ipairs", ItemKind::Function, "global function"),
    ("next", ItemKind::Function, "global function"),
    ("select", ItemKind::Function, "global function"),
    ("tonumber", ItemKind::Function, "global function"),
    ("tostring", ItemKind::Function, "global function"),
    ("require", ItemKind::Function, "global function"),
    ("setmetatable", ItemKind::Function, "global function"),
    ("getmetatable", ItemKind::Function, "global function"),
    ("assert", ItemKind::Function, "global function"),
    ("rawget", ItemKind::Function, "global function"),
    ("rawset", ItemKind::Function, "global function"),
    ("rawequal", ItemKind::Function, "global function"),
    ("rawlen", ItemKind::Function, "global function"),
    ("unpack", ItemKind::Function, "global function"),
    ("tick", ItemKind::Function, "global function"),
    ("time", ItemKind::Function, "global function"),
    ("wait", ItemKind::Function, "global function"),
    ("spawn", ItemKind::Function, "global function"),
    ("delay", ItemKind::Function, "global function"),
    ("settings", ItemKind::Function, "global function"),
    ("UserSettings", ItemKind::Function, "global function"),
    // Misc globals
    ("self", ItemKind::Local, "self"),
    ("shared", ItemKind::Global, "table"),
    ("_G", ItemKind::Global, "table"),
    ("_VERSION", ItemKind::Global, "string"),
];

const KNOWN_DATATYPES: &[&str] = &[
    "Vector3",
    "Vector2",
    "CFrame",
    "Color3",
    "UDim",
    "UDim2",
    "BrickColor",
    "TweenInfo",
    "NumberSequence",
    "ColorSequence",
    "NumberRange",
    "Ray",
    "Rect",
    "RaycastParams",
    "RaycastResult",
    "OverlapParams",
    "Random",
    "DateTime",
    "Font",
    "Region3",
    "PhysicalProperties",
    "Axes",
    "Faces",
    "PathWaypoint",
    "NumberSequenceKeypoint",
    "ColorSequenceKeypoint",
    "RBXScriptConnection",
];

fn is_known_datatype(name: &str) -> bool {
    KNOWN_DATATYPES.contains(&name)
}

fn is_library_name(name: &str) -> bool {
    matches!(
        name,
        "math"
            | "string"
            | "table"
            | "task"
            | "buffer"
            | "vector"
            | "bit32"
            | "utf8"
            | "os"
            | "debug"
            | "coroutine"
            | "Instance"
    ) || is_known_datatype(name)
}

fn known_property_datatype(class: &str, prop: &str) -> Option<&'static str> {
    match prop {
        "Position" | "Orientation" | "Rotation" | "Velocity" | "RotVelocity"
        | "AssemblyLinearVelocity" | "AssemblyAngularVelocity" | "AssemblyCenterOfMass"
        | "WorldPosition" | "WorldAxis" | "WorldSecondaryAxis" | "LookVector"
        | "RightVector" | "UpVector" | "LinearVelocity" | "AngularVelocity" | "Force"
        | "Gravity" => Some("Vector3"),
        "Size" => {
            if matches!(
                class,
                "GuiObject" | "Frame" | "TextLabel" | "TextButton" | "TextBox"
                    | "ImageLabel" | "ImageButton" | "ScrollingFrame" | "ViewportFrame"
                    | "CanvasGroup"
            ) {
                Some("UDim2")
            } else {
                Some("Vector3")
            }
        }
        "CFrame" | "WorldCFrame" | "CoordinateFrame" | "PivotOffset" | "Focus" | "Origin" => {
            Some("CFrame")
        }
        "Color" | "Color3" | "BackgroundColor3" | "BorderColor3" | "TextColor3"
        | "TextStrokeColor3" | "ImageColor3" | "PlaceholderColor3" | "Ambient"
        | "OutdoorAmbient" | "ColorShift_Bottom" | "ColorShift_Top" | "FogColor"
        | "FillColor" | "OutlineColor" => Some("Color3"),
        "BrickColor" | "TeamColor" => Some("BrickColor"),
        "AnchorPoint" | "AbsolutePosition" | "AbsoluteSize" | "CanvasPosition"
        | "AbsoluteCanvasSize" | "AbsoluteWindowSize" | "ViewportSize" => Some("Vector2"),
        "CanvasSize" => Some("UDim2"),
        "FontFace" => Some("Font"),
        _ => None,
    }
}

const SIGNAL_METHODS: &[(&str, &str)] = &[
    ("Connect", "Method · RBXScriptSignal"),
    ("Once", "Method · RBXScriptSignal"),
    ("Wait", "Method · RBXScriptSignal"),
    ("ConnectParallel", "Method · RBXScriptSignal"),
];

fn library_members(lib: &str) -> &'static [(&'static str, ItemKind, &'static str)] {
    match lib {
        "math" => &[
            ("abs", ItemKind::Function, "math.abs(x)"),
            ("acos", ItemKind::Function, "math.acos(x)"),
            ("asin", ItemKind::Function, "math.asin(x)"),
            ("atan", ItemKind::Function, "math.atan(x)"),
            ("atan2", ItemKind::Function, "math.atan2(y, x)"),
            ("ceil", ItemKind::Function, "math.ceil(x)"),
            ("clamp", ItemKind::Function, "math.clamp(x, min, max)"),
            ("cos", ItemKind::Function, "math.cos(x)"),
            ("cosh", ItemKind::Function, "math.cosh(x)"),
            ("deg", ItemKind::Function, "math.deg(x)"),
            ("exp", ItemKind::Function, "math.exp(x)"),
            ("floor", ItemKind::Function, "math.floor(x)"),
            ("fmod", ItemKind::Function, "math.fmod(x, y)"),
            ("frexp", ItemKind::Function, "math.frexp(x)"),
            ("huge", ItemKind::Field, "number"),
            ("isfinite", ItemKind::Function, "math.isfinite(x)"),
            ("isinf", ItemKind::Function, "math.isinf(x)"),
            ("isnan", ItemKind::Function, "math.isnan(x)"),
            ("ldexp", ItemKind::Function, "math.ldexp(m, e)"),
            ("lerp", ItemKind::Function, "math.lerp(a, b, t)"),
            ("log", ItemKind::Function, "math.log(x, base?)"),
            ("log10", ItemKind::Function, "math.log10(x)"),
            ("map", ItemKind::Function, "math.map(x, inMin, inMax, outMin, outMax)"),
            ("max", ItemKind::Function, "math.max(...)"),
            ("min", ItemKind::Function, "math.min(...)"),
            ("modf", ItemKind::Function, "math.modf(x)"),
            ("noise", ItemKind::Function, "math.noise(x, y?, z?)"),
            ("pi", ItemKind::Field, "number"),
            ("pow", ItemKind::Function, "math.pow(x, y)"),
            ("rad", ItemKind::Function, "math.rad(x)"),
            ("random", ItemKind::Function, "math.random(m?, n?)"),
            ("randomseed", ItemKind::Function, "math.randomseed(x)"),
            ("round", ItemKind::Function, "math.round(x)"),
            ("sign", ItemKind::Function, "math.sign(x)"),
            ("sin", ItemKind::Function, "math.sin(x)"),
            ("sinh", ItemKind::Function, "math.sinh(x)"),
            ("sqrt", ItemKind::Function, "math.sqrt(x)"),
            ("tan", ItemKind::Function, "math.tan(x)"),
            ("tanh", ItemKind::Function, "math.tanh(x)"),
        ],
        "string" => &[
            ("byte", ItemKind::Function, "string.byte(s, i?, j?)"),
            ("char", ItemKind::Function, "string.char(...)"),
            ("find", ItemKind::Function, "string.find(s, pattern, init?, plain?)"),
            ("format", ItemKind::Function, "string.format(fmt, ...)"),
            ("gmatch", ItemKind::Function, "string.gmatch(s, pattern)"),
            ("gsub", ItemKind::Function, "string.gsub(s, pattern, repl, n?)"),
            ("len", ItemKind::Function, "string.len(s)"),
            ("lower", ItemKind::Function, "string.lower(s)"),
            ("match", ItemKind::Function, "string.match(s, pattern, init?)"),
            ("pack", ItemKind::Function, "string.pack(fmt, ...)"),
            ("packsize", ItemKind::Function, "string.packsize(fmt)"),
            ("rep", ItemKind::Function, "string.rep(s, n)"),
            ("reverse", ItemKind::Function, "string.reverse(s)"),
            ("split", ItemKind::Function, "string.split(s, sep?)"),
            ("sub", ItemKind::Function, "string.sub(s, i, j?)"),
            ("unpack", ItemKind::Function, "string.unpack(fmt, s, pos?)"),
            ("upper", ItemKind::Function, "string.upper(s)"),
        ],
        "table" => &[
            ("clear", ItemKind::Function, "table.clear(t)"),
            ("clone", ItemKind::Function, "table.clone(t)"),
            ("concat", ItemKind::Function, "table.concat(t, sep?, i?, j?)"),
            ("create", ItemKind::Function, "table.create(count, value?)"),
            ("find", ItemKind::Function, "table.find(t, value, init?)"),
            ("freeze", ItemKind::Function, "table.freeze(t)"),
            ("insert", ItemKind::Function, "table.insert(t, pos?, value)"),
            ("isfrozen", ItemKind::Function, "table.isfrozen(t)"),
            ("maxn", ItemKind::Function, "table.maxn(t)"),
            ("move", ItemKind::Function, "table.move(src, a, b, t, dst?)"),
            ("pack", ItemKind::Function, "table.pack(...)"),
            ("remove", ItemKind::Function, "table.remove(t, pos?)"),
            ("sort", ItemKind::Function, "table.sort(t, comp?)"),
            ("unpack", ItemKind::Function, "table.unpack(t, i?, j?)"),
        ],
        "task" => &[
            ("cancel", ItemKind::Function, "task.cancel(thread)"),
            ("defer", ItemKind::Function, "task.defer(f, ...)"),
            ("delay", ItemKind::Function, "task.delay(duration, f, ...)"),
            ("desynchronize", ItemKind::Function, "task.desynchronize()"),
            ("spawn", ItemKind::Function, "task.spawn(f, ...)"),
            ("synchronize", ItemKind::Function, "task.synchronize()"),
            ("wait", ItemKind::Function, "task.wait(duration?)"),
        ],
        "buffer" => &[
            ("copy", ItemKind::Function, "buffer.copy(dst, dstOff, src, srcOff?, count?)"),
            ("create", ItemKind::Function, "buffer.create(size)"),
            ("fill", ItemKind::Function, "buffer.fill(b, offset, value, count?)"),
            ("fromstring", ItemKind::Function, "buffer.fromstring(s)"),
            ("len", ItemKind::Function, "buffer.len(b)"),
            ("readbits", ItemKind::Function, "buffer.readbits(b, bitOffset, bitCount)"),
            ("readf32", ItemKind::Function, "buffer.readf32(b, offset)"),
            ("readf64", ItemKind::Function, "buffer.readf64(b, offset)"),
            ("readi8", ItemKind::Function, "buffer.readi8(b, offset)"),
            ("readi16", ItemKind::Function, "buffer.readi16(b, offset)"),
            ("readi32", ItemKind::Function, "buffer.readi32(b, offset)"),
            ("readinteger", ItemKind::Function, "buffer.readinteger(b, offset)"),
            ("readstring", ItemKind::Function, "buffer.readstring(b, offset, count)"),
            ("readu8", ItemKind::Function, "buffer.readu8(b, offset)"),
            ("readu16", ItemKind::Function, "buffer.readu16(b, offset)"),
            ("readu32", ItemKind::Function, "buffer.readu32(b, offset)"),
            ("tostring", ItemKind::Function, "buffer.tostring(b)"),
            ("writebits", ItemKind::Function, "buffer.writebits(b, bitOffset, bitCount, v)"),
            ("writef32", ItemKind::Function, "buffer.writef32(b, offset, v)"),
            ("writef64", ItemKind::Function, "buffer.writef64(b, offset, v)"),
            ("writei8", ItemKind::Function, "buffer.writei8(b, offset, v)"),
            ("writei16", ItemKind::Function, "buffer.writei16(b, offset, v)"),
            ("writei32", ItemKind::Function, "buffer.writei32(b, offset, v)"),
            ("writeinteger", ItemKind::Function, "buffer.writeinteger(b, offset, v)"),
            ("writestring", ItemKind::Function, "buffer.writestring(b, offset, s, count?)"),
            ("writeu8", ItemKind::Function, "buffer.writeu8(b, offset, v)"),
            ("writeu16", ItemKind::Function, "buffer.writeu16(b, offset, v)"),
            ("writeu32", ItemKind::Function, "buffer.writeu32(b, offset, v)"),
        ],
        "vector" => &[
            ("abs", ItemKind::Function, "vector.abs(v)"),
            ("angle", ItemKind::Function, "vector.angle(a, b, axis?)"),
            ("ceil", ItemKind::Function, "vector.ceil(v)"),
            ("clamp", ItemKind::Function, "vector.clamp(v, min, max)"),
            ("create", ItemKind::Function, "vector.create(x, y, z?)"),
            ("cross", ItemKind::Function, "vector.cross(a, b)"),
            ("dot", ItemKind::Function, "vector.dot(a, b)"),
            ("floor", ItemKind::Function, "vector.floor(v)"),
            ("lerp", ItemKind::Function, "vector.lerp(a, b, t)"),
            ("magnitude", ItemKind::Function, "vector.magnitude(v)"),
            ("max", ItemKind::Function, "vector.max(...)"),
            ("min", ItemKind::Function, "vector.min(...)"),
            ("normalize", ItemKind::Function, "vector.normalize(v)"),
            ("one", ItemKind::Field, "vector"),
            ("sign", ItemKind::Function, "vector.sign(v)"),
            ("zero", ItemKind::Field, "vector"),
        ],
        "bit32" => &[
            ("arshift", ItemKind::Function, "bit32.arshift(x, disp)"),
            ("band", ItemKind::Function, "bit32.band(...)"),
            ("bnot", ItemKind::Function, "bit32.bnot(x)"),
            ("bor", ItemKind::Function, "bit32.bor(...)"),
            ("btest", ItemKind::Function, "bit32.btest(...)"),
            ("bxor", ItemKind::Function, "bit32.bxor(...)"),
            ("byteswap", ItemKind::Function, "bit32.byteswap(n)"),
            ("countlz", ItemKind::Function, "bit32.countlz(n)"),
            ("countrz", ItemKind::Function, "bit32.countrz(n)"),
            ("extract", ItemKind::Function, "bit32.extract(n, field, width?)"),
            ("lrotate", ItemKind::Function, "bit32.lrotate(x, disp)"),
            ("lshift", ItemKind::Function, "bit32.lshift(x, disp)"),
            ("replace", ItemKind::Function, "bit32.replace(n, v, field, width?)"),
            ("rrotate", ItemKind::Function, "bit32.rrotate(x, disp)"),
            ("rshift", ItemKind::Function, "bit32.rshift(x, disp)"),
        ],
        "utf8" => &[
            ("char", ItemKind::Function, "utf8.char(...)"),
            ("charpattern", ItemKind::Field, "string"),
            ("codepoint", ItemKind::Function, "utf8.codepoint(s, i?, j?)"),
            ("codes", ItemKind::Function, "utf8.codes(s)"),
            ("graphemes", ItemKind::Function, "utf8.graphemes(s, i?, j?)"),
            ("len", ItemKind::Function, "utf8.len(s, i?, j?)"),
            ("nfcnormalize", ItemKind::Function, "utf8.nfcnormalize(s)"),
            ("nfdnormalize", ItemKind::Function, "utf8.nfdnormalize(s)"),
            ("offset", ItemKind::Function, "utf8.offset(s, n, i?)"),
        ],
        "os" => &[
            ("clock", ItemKind::Function, "os.clock()"),
            ("date", ItemKind::Function, "os.date(format?, time?)"),
            ("difftime", ItemKind::Function, "os.difftime(t2, t1)"),
            ("time", ItemKind::Function, "os.time(table?)"),
        ],
        "debug" => &[
            ("dumpheap", ItemKind::Function, "debug.dumpheap()"),
            ("getmemorycategory", ItemKind::Function, "debug.getmemorycategory()"),
            ("info", ItemKind::Function, "debug.info(levelOrFn, what)"),
            ("profilebegin", ItemKind::Function, "debug.profilebegin(label)"),
            ("profileend", ItemKind::Function, "debug.profileend()"),
            ("resetmemorycategory", ItemKind::Function, "debug.resetmemorycategory()"),
            ("setmemorycategory", ItemKind::Function, "debug.setmemorycategory(tag)"),
            ("traceback", ItemKind::Function, "debug.traceback(message?, level?)"),
        ],
        "coroutine" => &[
            ("close", ItemKind::Function, "coroutine.close(co)"),
            ("create", ItemKind::Function, "coroutine.create(f)"),
            ("finally", ItemKind::Function, "coroutine.finally(f)"),
            ("isyieldable", ItemKind::Function, "coroutine.isyieldable()"),
            ("resume", ItemKind::Function, "coroutine.resume(co, ...)"),
            ("running", ItemKind::Function, "coroutine.running()"),
            ("status", ItemKind::Function, "coroutine.status(co)"),
            ("wrap", ItemKind::Function, "coroutine.wrap(f)"),
            ("yield", ItemKind::Function, "coroutine.yield(...)"),
        ],
        "Instance" => &[
            ("new", ItemKind::Function, "Instance.new(className, parent?)"),
            ("fromExisting", ItemKind::Function, "Instance.fromExisting(instance)"),
        ],
        "Vector3" => &[
            ("new", ItemKind::Function, "Vector3.new(x?, y?, z?)"),
            ("FromNormalId", ItemKind::Function, "Vector3.FromNormalId(normalId)"),
            ("FromAxis", ItemKind::Function, "Vector3.FromAxis(axis)"),
            ("zero", ItemKind::Property, "Vector3"),
            ("one", ItemKind::Property, "Vector3"),
            ("xAxis", ItemKind::Property, "Vector3"),
            ("yAxis", ItemKind::Property, "Vector3"),
            ("zAxis", ItemKind::Property, "Vector3"),
        ],
        "Vector2" => &[
            ("new", ItemKind::Function, "Vector2.new(x?, y?)"),
            ("zero", ItemKind::Property, "Vector2"),
            ("one", ItemKind::Property, "Vector2"),
            ("xAxis", ItemKind::Property, "Vector2"),
            ("yAxis", ItemKind::Property, "Vector2"),
        ],
        "CFrame" => &[
            ("new", ItemKind::Function, "CFrame.new(...)"),
            ("Angles", ItemKind::Function, "CFrame.Angles(rx, ry, rz)"),
            ("fromEulerAngles", ItemKind::Function, "CFrame.fromEulerAngles(rx, ry, rz, order?)"),
            ("fromEulerAnglesXYZ", ItemKind::Function, "CFrame.fromEulerAnglesXYZ(rx, ry, rz)"),
            ("fromEulerAnglesYXZ", ItemKind::Function, "CFrame.fromEulerAnglesYXZ(rx, ry, rz)"),
            ("fromAxisAngle", ItemKind::Function, "CFrame.fromAxisAngle(v, r)"),
            ("fromMatrix", ItemKind::Function, "CFrame.fromMatrix(pos, vx, vy, vz?)"),
            ("fromOrientation", ItemKind::Function, "CFrame.fromOrientation(rx, ry, rz)"),
            ("fromRotationBetweenVectors", ItemKind::Function, "CFrame.fromRotationBetweenVectors(from, to)"),
            ("lookAt", ItemKind::Function, "CFrame.lookAt(at, lookAt, up?)"),
            ("lookAlong", ItemKind::Function, "CFrame.lookAlong(at, direction, up?)"),
            ("identity", ItemKind::Property, "CFrame"),
        ],
        "Color3" => &[
            ("new", ItemKind::Function, "Color3.new(r?, g?, b?)"),
            ("fromRGB", ItemKind::Function, "Color3.fromRGB(r?, g?, b?)"),
            ("fromHSV", ItemKind::Function, "Color3.fromHSV(h, s, v)"),
            ("fromHex", ItemKind::Function, "Color3.fromHex(hex)"),
            ("toHSV", ItemKind::Function, "Color3.toHSV(color)"),
        ],
        "UDim" => &[("new", ItemKind::Function, "UDim.new(scale?, offset?)")],
        "UDim2" => &[
            ("new", ItemKind::Function, "UDim2.new(xS, xO, yS, yO)"),
            ("fromScale", ItemKind::Function, "UDim2.fromScale(x, y)"),
            ("fromOffset", ItemKind::Function, "UDim2.fromOffset(x, y)"),
        ],
        "BrickColor" => &[
            ("new", ItemKind::Function, "BrickColor.new(val)"),
            ("palette", ItemKind::Function, "BrickColor.palette(n)"),
            ("random", ItemKind::Function, "BrickColor.random()"),
            ("White", ItemKind::Function, "BrickColor.White()"),
            ("Gray", ItemKind::Function, "BrickColor.Gray()"),
            ("DarkGray", ItemKind::Function, "BrickColor.DarkGray()"),
            ("Black", ItemKind::Function, "BrickColor.Black()"),
            ("Red", ItemKind::Function, "BrickColor.Red()"),
            ("Yellow", ItemKind::Function, "BrickColor.Yellow()"),
            ("Green", ItemKind::Function, "BrickColor.Green()"),
            ("Blue", ItemKind::Function, "BrickColor.Blue()"),
        ],
        "TweenInfo" => &[(
            "new",
            ItemKind::Function,
            "TweenInfo.new(time?, style?, dir?, repeat?, reverses?, delay?)",
        )],
        "NumberSequence" => &[("new", ItemKind::Function, "NumberSequence.new(n)")],
        "ColorSequence" => &[("new", ItemKind::Function, "ColorSequence.new(c)")],
        "NumberRange" => &[("new", ItemKind::Function, "NumberRange.new(min, max?)")],
        "Ray" => &[("new", ItemKind::Function, "Ray.new(origin, direction)")],
        "Rect" => &[("new", ItemKind::Function, "Rect.new(min, max)")],
        "RaycastParams" => &[("new", ItemKind::Function, "RaycastParams.new()")],
        "OverlapParams" => &[("new", ItemKind::Function, "OverlapParams.new()")],
        "Random" => &[("new", ItemKind::Function, "Random.new(seed?)")],
        "DateTime" => &[
            ("now", ItemKind::Function, "DateTime.now()"),
            ("fromUnixTimestamp", ItemKind::Function, "DateTime.fromUnixTimestamp(sec)"),
            ("fromUnixTimestampMillis", ItemKind::Function, "DateTime.fromUnixTimestampMillis(ms)"),
            ("fromUniversalTime", ItemKind::Function, "DateTime.fromUniversalTime(...)"),
            ("fromLocalTime", ItemKind::Function, "DateTime.fromLocalTime(...)"),
            ("fromIsoDate", ItemKind::Function, "DateTime.fromIsoDate(iso)"),
        ],
        "Font" => &[
            ("new", ItemKind::Function, "Font.new(family, weight?, style?)"),
            ("fromName", ItemKind::Function, "Font.fromName(name, weight?, style?)"),
            ("fromId", ItemKind::Function, "Font.fromId(id, weight?, style?)"),
            ("fromEnum", ItemKind::Function, "Font.fromEnum(fontEnum)"),
        ],
        "Region3" => &[("new", ItemKind::Function, "Region3.new(min, max)")],
        "PhysicalProperties" => &[("new", ItemKind::Function, "PhysicalProperties.new(...) ")],
        "Axes" => &[("new", ItemKind::Function, "Axes.new(...)")],
        "Faces" => &[("new", ItemKind::Function, "Faces.new(...)")],
        "PathWaypoint" => &[("new", ItemKind::Function, "PathWaypoint.new(pos, action, label?)")],
        "NumberSequenceKeypoint" => {
            &[("new", ItemKind::Function, "NumberSequenceKeypoint.new(time, value, envelope?)")]
        }
        "ColorSequenceKeypoint" => {
            &[("new", ItemKind::Function, "ColorSequenceKeypoint.new(time, color)")]
        }
        _ => &[],
    }
}

fn datatype_properties(dt: &str) -> &'static [(&'static str, &'static str)] {
    match dt {
        "Vector3" => &[
            ("X", "Property · Vector3"),
            ("Y", "Property · Vector3"),
            ("Z", "Property · Vector3"),
            ("Magnitude", "Property · Vector3"),
            ("Unit", "Property · Vector3"),
        ],
        "Vector2" => &[
            ("X", "Property · Vector2"),
            ("Y", "Property · Vector2"),
            ("Magnitude", "Property · Vector2"),
            ("Unit", "Property · Vector2"),
        ],
        "CFrame" => &[
            ("Position", "Property · CFrame"),
            ("Rotation", "Property · CFrame"),
            ("LookVector", "Property · CFrame"),
            ("RightVector", "Property · CFrame"),
            ("UpVector", "Property · CFrame"),
            ("XVector", "Property · CFrame"),
            ("YVector", "Property · CFrame"),
            ("ZVector", "Property · CFrame"),
            ("X", "Property · CFrame"),
            ("Y", "Property · CFrame"),
            ("Z", "Property · CFrame"),
        ],
        "Color3" => &[
            ("R", "Property · Color3"),
            ("G", "Property · Color3"),
            ("B", "Property · Color3"),
        ],
        "UDim" => &[("Scale", "Property · UDim"), ("Offset", "Property · UDim")],
        "UDim2" => &[
            ("X", "Property · UDim2"),
            ("Y", "Property · UDim2"),
            ("Width", "Property · UDim2"),
            ("Height", "Property · UDim2"),
        ],
        "BrickColor" => &[
            ("Name", "Property · BrickColor"),
            ("Number", "Property · BrickColor"),
            ("Color", "Property · BrickColor"),
            ("r", "Property · BrickColor"),
            ("g", "Property · BrickColor"),
            ("b", "Property · BrickColor"),
        ],
        "TweenInfo" => &[
            ("Time", "Property · TweenInfo"),
            ("EasingStyle", "Property · TweenInfo"),
            ("EasingDirection", "Property · TweenInfo"),
            ("RepeatCount", "Property · TweenInfo"),
            ("Reverses", "Property · TweenInfo"),
            ("DelayTime", "Property · TweenInfo"),
        ],
        "NumberRange" => &[("Min", "Property · NumberRange"), ("Max", "Property · NumberRange")],
        "NumberSequence" => &[("Keypoints", "Property · NumberSequence")],
        "ColorSequence" => &[("Keypoints", "Property · ColorSequence")],
        "Ray" => &[
            ("Origin", "Property · Ray"),
            ("Direction", "Property · Ray"),
            ("Unit", "Property · Ray"),
        ],
        "Rect" => &[
            ("Min", "Property · Rect"),
            ("Max", "Property · Rect"),
            ("Width", "Property · Rect"),
            ("Height", "Property · Rect"),
        ],
        "RaycastParams" => &[
            ("FilterDescendantsInstances", "Property · RaycastParams"),
            ("FilterType", "Property · RaycastParams"),
            ("IgnoreWater", "Property · RaycastParams"),
            ("CollisionGroup", "Property · RaycastParams"),
            ("RespectCanCollide", "Property · RaycastParams"),
            ("BruteForceAllSlow", "Property · RaycastParams"),
        ],
        "OverlapParams" => &[
            ("FilterDescendantsInstances", "Property · OverlapParams"),
            ("FilterType", "Property · OverlapParams"),
            ("MaxParts", "Property · OverlapParams"),
            ("CollisionGroup", "Property · OverlapParams"),
            ("RespectCanCollide", "Property · OverlapParams"),
            ("BruteForceAllSlow", "Property · OverlapParams"),
        ],
        "RaycastResult" => &[
            ("Instance", "Property · RaycastResult"),
            ("Position", "Property · RaycastResult"),
            ("Distance", "Property · RaycastResult"),
            ("Material", "Property · RaycastResult"),
            ("Normal", "Property · RaycastResult"),
        ],
        "DateTime" => &[
            ("UnixTimestamp", "Property · DateTime"),
            ("UnixTimestampMillis", "Property · DateTime"),
        ],
        "Font" => &[
            ("Family", "Property · Font"),
            ("Weight", "Property · Font"),
            ("Style", "Property · Font"),
            ("Bold", "Property · Font"),
        ],
        "RBXScriptConnection" => &[("Connected", "Property · RBXScriptConnection")],
        _ => &[],
    }
}

fn datatype_methods(dt: &str) -> &'static [(&'static str, &'static str)] {
    match dt {
        "Vector3" => &[
            ("Dot", "Method · Vector3"),
            ("Cross", "Method · Vector3"),
            ("Lerp", "Method · Vector3"),
            ("Abs", "Method · Vector3"),
            ("Ceil", "Method · Vector3"),
            ("Floor", "Method · Vector3"),
            ("Sign", "Method · Vector3"),
            ("Max", "Method · Vector3"),
            ("Min", "Method · Vector3"),
            ("FuzzyEq", "Method · Vector3"),
            ("Angle", "Method · Vector3"),
        ],
        "Vector2" => &[
            ("Dot", "Method · Vector2"),
            ("Cross", "Method · Vector2"),
            ("Lerp", "Method · Vector2"),
            ("Abs", "Method · Vector2"),
            ("Ceil", "Method · Vector2"),
            ("Floor", "Method · Vector2"),
            ("Sign", "Method · Vector2"),
            ("Max", "Method · Vector2"),
            ("Min", "Method · Vector2"),
            ("FuzzyEq", "Method · Vector2"),
            ("Angle", "Method · Vector2"),
        ],
        "CFrame" => &[
            ("Inverse", "Method · CFrame"),
            ("Lerp", "Method · CFrame"),
            ("Orthonormalize", "Method · CFrame"),
            ("ToWorldSpace", "Method · CFrame"),
            ("ToObjectSpace", "Method · CFrame"),
            ("PointToWorldSpace", "Method · CFrame"),
            ("PointToObjectSpace", "Method · CFrame"),
            ("VectorToWorldSpace", "Method · CFrame"),
            ("VectorToObjectSpace", "Method · CFrame"),
            ("GetComponents", "Method · CFrame"),
            ("ToEulerAnglesXYZ", "Method · CFrame"),
            ("ToEulerAnglesYXZ", "Method · CFrame"),
            ("ToOrientation", "Method · CFrame"),
            ("ToAxisAngle", "Method · CFrame"),
            ("FuzzyEq", "Method · CFrame"),
        ],
        "Color3" => &[
            ("Lerp", "Method · Color3"),
            ("ToHSV", "Method · Color3"),
            ("ToHex", "Method · Color3"),
        ],
        "UDim2" => &[("Lerp", "Method · UDim2")],
        "Ray" => &[
            ("ClosestPoint", "Method · Ray"),
            ("Distance", "Method · Ray"),
        ],
        "RaycastParams" => &[("AddToFilter", "Method · RaycastParams")],
        "OverlapParams" => &[("AddToFilter", "Method · OverlapParams")],
        "Random" => &[
            ("NextNumber", "Method · Random"),
            ("NextInteger", "Method · Random"),
            ("NextUnitVector", "Method · Random"),
            ("Shuffle", "Method · Random"),
            ("Clone", "Method · Random"),
        ],
        "DateTime" => &[
            ("ToUniversalTime", "Method · DateTime"),
            ("ToLocalTime", "Method · DateTime"),
            ("ToIsoDate", "Method · DateTime"),
            ("FormatUniversalTime", "Method · DateTime"),
            ("FormatLocalTime", "Method · DateTime"),
        ],
        "RBXScriptConnection" => &[("Disconnect", "Method · RBXScriptConnection")],
        "string" => &[
            ("byte", "Method · string"),
            ("find", "Method · string"),
            ("format", "Method · string"),
            ("gmatch", "Method · string"),
            ("gsub", "Method · string"),
            ("len", "Method · string"),
            ("lower", "Method · string"),
            ("match", "Method · string"),
            ("rep", "Method · string"),
            ("reverse", "Method · string"),
            ("split", "Method · string"),
            ("sub", "Method · string"),
            ("upper", "Method · string"),
        ],
        _ => &[],
    }
}

fn gather_fallback_instance_members(op: AccessOp, op_pos: usize, out: &mut Vec<Item>) {
    const FALLBACK_METHODS: &[&str] = &[
        "FindFirstChild",
        "FindFirstChildOfClass",
        "FindFirstChildWhichIsA",
        "WaitForChild",
        "GetChildren",
        "GetDescendants",
        "Clone",
        "Destroy",
        "IsA",
        "IsDescendantOf",
        "GetAttribute",
        "SetAttribute",
        "GetPropertyChangedSignal",
    ];
    match op {
        AccessOp::Dot => {
            for &p in &["Name", "Parent", "ClassName", "Archivable"] {
                out.push(Item::new(p, ItemKind::Property, "Property · Instance"));
            }
            for &e in &["Changed", "ChildAdded", "ChildRemoved", "Destroying", "AncestryChanged"] {
                out.push(Item::new(e, ItemKind::Event, "Event · Instance"));
            }
            for &m in FALLBACK_METHODS {
                let mut item = Item::new(m, ItemKind::Method, "Method · Instance");
                item.insert_text = format!(":{m}");
                item.replace_start = Some(op_pos);
                item.sort_boost = -12;
                out.push(item);
            }
        }
        AccessOp::Colon => {
            for &m in FALLBACK_METHODS {
                out.push(Item::new(m, ItemKind::Method, "Method · Instance"));
            }
        }
    }
}

const COMMON_SERVICES: &[&str] = &[
    "Workspace",
    "Players",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "Lighting",
    "RunService",
    "TweenService",
    "UserInputService",
    "HttpService",
    "SoundService",
    "Debris",
    "CollectionService",
    "ContextActionService",
    "GuiService",
    "MarketplaceService",
    "DataStoreService",
    "MessagingService",
    "MemoryStoreService",
    "PathfindingService",
    "PhysicsService",
    "ProximityPromptService",
    "ReplicatedFirst",
    "Teams",
    "TextService",
    "TextChatService",
    "TeleportService",
    "ContentProvider",
    "LocalizationService",
    "PolicyService",
    "VRService",
    "BadgeService",
    "GroupService",
    "InsertService",
    "AssetService",
    "ChangeHistoryService",
    "Selection",
    "StudioService",
    "ScriptEditorService",
    "LogService",
    "MaterialService",
];

const COMMON_CLASSES: &[&str] = &[
    "Part",
    "MeshPart",
    "WedgePart",
    "Model",
    "Folder",
    "Script",
    "LocalScript",
    "ModuleScript",
    "ScreenGui",
    "Frame",
    "TextLabel",
    "TextButton",
    "TextBox",
    "ImageLabel",
    "ImageButton",
    "ScrollingFrame",
    "UIListLayout",
    "UIGridLayout",
    "UICorner",
    "UIStroke",
    "UIPadding",
    "Sound",
    "PointLight",
    "SpotLight",
    "SurfaceLight",
    "Attachment",
    "WeldConstraint",
    "Motor6D",
    "RemoteEvent",
    "RemoteFunction",
    "BindableEvent",
    "BindableFunction",
    "Humanoid",
    "Animation",
    "Animator",
    "Highlight",
    "ParticleEmitter",
    "Beam",
    "Trail",
    "BillboardGui",
    "SurfaceGui",
    "ProximityPrompt",
    "ClickDetector",
    "Tool",
    "SpawnLocation",
    "Camera",
    "BasePart",
    "Instance",
];

const FALLBACK_ENUMS: &[&str] = &[
    "Material",
    "KeyCode",
    "UserInputType",
    "EasingStyle",
    "EasingDirection",
    "PartType",
    "Font",
    "TextXAlignment",
    "TextYAlignment",
    "RaycastFilterType",
    "HumanoidStateType",
];

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    const CFG: Cfg = Cfg {
        enabled: true,
        on_type: true,
        show_plugin_methods: false,
        acceptance: AcceptBehavior::InsertOnEnterReplaceOnTab,
    };

    fn complete_at(
        src: &str,
        dom: Option<&WeakDom>,
        script_ref: Option<Ref>,
        cfg: &Cfg,
        manual: bool,
    ) -> Option<(CompletionSpan, Vec<Item>)> {
        let at = src.find('|').unwrap();
        let clean = src.replacen('|', "", 1);
        complete(&clean, at, dom, script_ref, &[], cfg, manual)
    }

    fn labels(res: &Option<(CompletionSpan, Vec<Item>)>) -> Vec<&str> {
        res.as_ref()
            .map(|(_, items)| items.iter().map(|i| i.label.as_str()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn keywords_globals_and_locals_complete() {
        let src = "local myCounter = 1\nlocal function myHelper(myParam)\n\tmy|\nend";
        let res = complete_at(src, None, None, &CFG, false);
        let names = labels(&res);
        assert!(names.contains(&"myCounter"), "{names:?}");
        assert!(names.contains(&"myHelper"), "{names:?}");
        assert!(names.contains(&"myParam"), "{names:?}");

        // Keywords and globals.
        let kw = complete_at("loc|", None, None, &CFG, false);
        assert_eq!(labels(&kw)[0], "local");

        let gl = complete_at("pr|", None, None, &CFG, false);
        assert!(labels(&gl).contains(&"print"));
        assert!(labels(&gl).contains(&"pairs"));
    }

    #[test]
    fn no_autocomplete_in_comments_or_plain_strings() {
        assert!(complete_at("-- loc|", None, None, &CFG, true).is_none());
        assert!(complete_at("local s = \"loc|\"", None, None, &CFG, true).is_none());
        assert!(complete_at("local n = 12.|", None, None, &CFG, true).is_none());
    }

    #[test]
    fn dot_vs_colon_respects_properties_events_vs_methods() {
        // Instance.new("Part") inferred as Part.
        let dot_res = complete_at("local p = Instance.new(\"Part\")\np.|", None, None, &CFG, false);
        let (dot_span, dot_items) = dot_res.as_ref().unwrap();
        let dot_names: Vec<&str> = dot_items.iter().map(|i| i.label.as_str()).collect();
        // Properties and events appear on `.`.
        assert!(dot_names.contains(&"Name"), "{dot_names:?}");
        assert!(dot_names.contains(&"Parent"), "{dot_names:?}");
        if api::get().is_some() {
            assert!(dot_names.contains(&"Anchored"));
            assert!(dot_names.contains(&"Touched"));
        }
        // Typing a method after `.` suggests it with `.` -> `:` rewrite (Studio parity).
        let dot_des = complete_at("local p = Instance.new(\"Part\")\np.Des|", None, None, &CFG, false);
        let (des_span, des_items) = dot_des.as_ref().unwrap();
        let destroy = des_items
            .iter()
            .find(|i| i.label == "Destroy")
            .expect("Destroy method should appear via dot-to-colon conversion");
        assert_eq!(destroy.insert_text, ":Destroy");
        assert!(destroy.replace_start.is_some());
        let mut src_des = "local p = Instance.new(\"Part\")\np.Des".to_string();
        let caret = apply_completion(&mut src_des, des_span, destroy, AcceptKey::Tab, AcceptBehavior::Replace);
        assert_eq!(src_des, "local p = Instance.new(\"Part\")\np:Destroy()");
        assert_eq!(caret, src_des.len());
        let _ = dot_span;

        let colon_res = complete_at("local p = Instance.new(\"Part\")\np:|", None, None, &CFG, false);
        let colon_items = &colon_res.as_ref().unwrap().1;
        let colon_names: Vec<&str> = colon_items.iter().map(|i| i.label.as_str()).collect();
        // Methods appear on `:`, properties/events do NOT.
        assert!(colon_names.contains(&"Destroy"), "{colon_names:?}");
        assert!(colon_names.contains(&"FindFirstChild"), "{colon_names:?}");
        assert!(!colon_names.contains(&"Anchored"), "Property should not appear after `:`");
        assert!(!colon_names.contains(&"Touched"), "Event should not appear after `:`");
    }

    #[test]
    fn get_service_inference_and_string_completion() {
        // Inside `game:GetService("Tw|")` -> suggests TweenService.
        let svc_str = complete_at("local ts = game:GetService(\"Tw|\")", None, None, &CFG, false);
        let svc_names = labels(&svc_str);
        assert_eq!(svc_names.first().copied(), Some("TweenService"), "{svc_names:?}");

        // After `local ts = game:GetService("TweenService")`, `ts:` suggests TweenService methods!
        let ts_colon = complete_at(
            "local ts = game:GetService(\"TweenService\")\nts:Cre|",
            None,
            None,
            &CFG,
            false,
        );
        if api::get().is_some() {
            let names = labels(&ts_colon);
            assert_eq!(names.first().copied(), Some("Create"), "{names:?}");
        }

        // Inline chain `game:GetService("TweenService"):Cre|`.
        let inline = complete_at("game:GetService(\"TweenService\"):Cre|", None, None, &CFG, false);
        if api::get().is_some() {
            assert_eq!(labels(&inline).first().copied(), Some("Create"));
        }

        // `game.` suggests services.
        let game_dot = complete_at("game.Repl|", None, None, &CFG, false);
        assert!(labels(&game_dot).contains(&"ReplicatedStorage"));
    }

    #[test]
    fn instance_new_and_isa_string_completion() {
        let new_str = complete_at("local p = Instance.new(\"Par|\")", None, None, &CFG, false);
        let names = labels(&new_str);
        assert_eq!(names.first().copied(), Some("Part"), "{names:?}");

        let isa_str = complete_at("if x:IsA(\"BaseP|\")", None, None, &CFG, false);
        let isa_names = labels(&isa_str);
        assert_eq!(isa_names.first().copied(), Some("BasePart"), "{isa_names:?}");
    }

    #[test]
    fn dom_children_and_script_parent_inference() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let part = dom.insert(ws, InstanceBuilder::new("Part").with_name("HeroPart"));
        let script = dom.insert(part, InstanceBuilder::new("Script").with_name("Main"));

        // `workspace.` suggests DOM child `HeroPart`.
        let ws_dot = complete_at("workspace.Hero|", Some(&dom), Some(script), &CFG, false);
        assert_eq!(labels(&ws_dot).first().copied(), Some("HeroPart"));

        // `script.Parent.` resolves to `HeroPart` (class `Part`) and suggests `Main` + `Part` props.
        let parent_dot = complete_at("script.Parent.Ma|", Some(&dom), Some(script), &CFG, false);
        assert!(labels(&parent_dot).contains(&"Main"));
        if api::get().is_some() {
            let parent_anch = complete_at("script.Parent.Anch|", Some(&dom), Some(script), &CFG, false);
            assert_eq!(labels(&parent_anch).first().copied(), Some("Anchored"));
            // `script.Parent.Touched:` resolves Event -> RBXScriptSignal -> `:Connect`.
            let sig = complete_at("script.Parent.Touched:Con|", Some(&dom), Some(script), &CFG, false);
            assert_eq!(labels(&sig).first().copied(), Some("Connect"));
        }
    }

    #[test]
    fn stdlib_datatypes_and_enums() {
        // Stdlib `math.`, `task.`, `string.`, `table.`
        assert_eq!(labels(&complete_at("math.cl|", None, None, &CFG, false)).first().copied(), Some("clamp"));
        assert_eq!(labels(&complete_at("task.sp|", None, None, &CFG, false)).first().copied(), Some("spawn"));
        assert_eq!(labels(&complete_at("string.fo|", None, None, &CFG, false)).first().copied(), Some("format"));
        assert_eq!(labels(&complete_at("table.ins|", None, None, &CFG, false)).first().copied(), Some("insert"));

        // Datatype static constructors & instance properties/methods.
        assert_eq!(labels(&complete_at("Vector3.n|", None, None, &CFG, false)).first().copied(), Some("new"));
        assert_eq!(labels(&complete_at("Color3.fromR|", None, None, &CFG, false)).first().copied(), Some("fromRGB"));
        let v_dot = complete_at("local v = Vector3.new(1, 2, 3)\nv.Mag|", None, None, &CFG, false);
        assert_eq!(labels(&v_dot).first().copied(), Some("Magnitude"));
        let v_colon = complete_at("local v = Vector3.new(1, 2, 3)\nv:Cr|", None, None, &CFG, false);
        assert_eq!(labels(&v_colon).first().copied(), Some("Cross"));

        // Property -> datatype inference (`part.Position.`).
        let pos_dot = complete_at("local p = Instance.new(\"Part\")\np.Position.Mag|", None, None, &CFG, false);
        assert_eq!(labels(&pos_dot).first().copied(), Some("Magnitude"));

        // Luau type annotations (`local c: CFrame` and `local x: Vec|`).
        let cf_dot = complete_at("local c: CFrame\nc.Look|", None, None, &CFG, false);
        assert_eq!(labels(&cf_dot).first().copied(), Some("LookVector"));
        let ann = complete_at("local x: Vec|", None, None, &CFG, false);
        assert!(labels(&ann).contains(&"Vector3"));

        // Enums (`Enum.` and `Enum.Material.`).
        let enum_root = complete_at("Enum.Mat|", None, None, &CFG, false);
        assert!(labels(&enum_root).contains(&"Material"));
        if api::get().is_some() {
            let enum_item = complete_at("Enum.Material.Neo|", None, None, &CFG, false);
            assert_eq!(labels(&enum_item).first().copied(), Some("Neon"));
        }
    }

    #[test]
    fn user_table_fields_and_methods() {
        let src = "local Player = {\n\tHealth = 100,\n}\nfunction Player:TakeDamage(amt)\nend\nPlayer.MaxHealth = 200\nPlayer.";
        let dot = complete(src, src.len(), None, None, &[], &CFG, false);
        let dot_names = labels(&dot);
        assert!(dot_names.contains(&"Health"), "{dot_names:?}");
        assert!(dot_names.contains(&"MaxHealth"), "{dot_names:?}");

        let src_colon = "local Player = { Health = 100 }\nfunction Player:TakeDamage(amt)\nend\nPlayer:";
        let col = complete(src_colon, src_colon.len(), None, None, &[], &CFG, false);
        assert_eq!(labels(&col).first().copied(), Some("TakeDamage"));
    }

    #[test]
    fn fuzzy_filtering_and_ranking() {
        // CamelCase acronym matching: `ffc` matches `FindFirstChild`!
        assert!(match_score("FindFirstChild", "ffc").is_some());
        // Exact prefix beats case-insensitive prefix beats fuzzy subsequence.
        let s_exact = match_score("Part", "Part").unwrap();
        let s_prefix = match_score("ParticleEmitter", "Par").unwrap();
        let s_ci = match_score("part", "Par").unwrap();
        let s_fuzzy = match_score("ParentPart", "prt").unwrap();
        assert!(s_exact > s_prefix);
        assert!(s_prefix > s_ci);
        assert!(s_ci > s_fuzzy);

        let res = complete_at("local p = Instance.new(\"Part\")\np:ffc|", None, None, &CFG, false);
        let names = labels(&res);
        assert!(names.contains(&"FindFirstChild"), "{names:?}");
    }

    #[test]
    fn plugin_security_setting_honored() {
        let Some(api_db) = api::get() else { return };
        // Find a known PluginSecurity method on an accessible class if present.
        let plugin_method = api_db
            .classes
            .get("ChangeHistoryService")
            .and_then(|c| {
                c.members
                    .iter()
                    .find(|(_, m)| m.kind == ApiKind::Function && !m.hidden && m.security == "PluginSecurity")
                    .map(|(n, _)| n.clone())
            });
        let Some(mname) = plugin_method else { return };

        let src = format!("local chs = game:GetService(\"ChangeHistoryService\")\nchs:{mname}|");
        let hidden = complete_at(&src, None, None, &CFG, false);
        assert!(!labels(&hidden).contains(&mname.as_str()));

        let shown_cfg = Cfg { show_plugin_methods: true, ..CFG };
        let shown = complete_at(&src, None, None, &shown_cfg, false);
        assert!(labels(&shown).contains(&mname.as_str()));
    }

    #[test]
    fn apply_completion_insert_vs_replace_behavior() {
        let item = Item::new("Baseplate", ItemKind::Instance, "Child");

        // Mid-word caret: `workspace.Bas|ePart`
        let src = "workspace.BasePart";
        let span = CompletionSpan {
            replace_start: 10,
            cursor: 13,
            word_end: 18,
            prefix: "Bas".to_string(),
        };

        // InsertOnEnterReplaceOnTab (Studio default):
        let mut t_enter = src.to_string();
        let cur_enter = apply_completion(
            &mut t_enter,
            &span,
            &item,
            AcceptKey::Enter,
            AcceptBehavior::InsertOnEnterReplaceOnTab,
        );
        assert_eq!(t_enter, "workspace.BaseplateePart");
        assert_eq!(cur_enter, 19);

        let mut t_tab = src.to_string();
        let cur_tab = apply_completion(
            &mut t_tab,
            &span,
            &item,
            AcceptKey::Tab,
            AcceptBehavior::InsertOnEnterReplaceOnTab,
        );
        assert_eq!(t_tab, "workspace.Baseplate");
        assert_eq!(cur_tab, 19);

        // ReplaceOnEnterInsertOnTab:
        let mut t_re = src.to_string();
        apply_completion(
            &mut t_re,
            &span,
            &item,
            AcceptKey::Enter,
            AcceptBehavior::ReplaceOnEnterInsertOnTab,
        );
        assert_eq!(t_re, "workspace.Baseplate");

        // Inside quotes: preserves closing quote.
        let qsrc = "game:GetService(\"Tw\")";
        let qspan = CompletionSpan {
            replace_start: 17,
            cursor: 19,
            word_end: 19,
            prefix: "Tw".to_string(),
        };
        let mut t_q = qsrc.to_string();
        let cur_q = apply_completion(
            &mut t_q,
            &qspan,
            &Item::new("TweenService", ItemKind::Service, "Service"),
            AcceptKey::Enter,
            AcceptBehavior::InsertOnEnterReplaceOnTab,
        );
        assert_eq!(t_q, "game:GetService(\"TweenService\")");
        assert_eq!(cur_q, 29);
    }

    #[test]
    fn keyboard_navigation_accept_escape_and_ctrl_space() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("ac_test");
        let mut text = "loc".to_string();
        let mut ac = State::default();

        let key = |k: Key, m: egui::Modifiers| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: m,
        };

        // Prime TextEditState with cursor at end.
        let run_frame = |ctx: &egui::Context, text: &mut String, events: Vec<Event>| {
            let input = egui::RawInput { events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                ui.add(egui::TextEdit::multiline(text).id(id).code_editor().lock_focus(true));
            });
            out.textures_delta.clear();
        };
        run_frame(&ctx, &mut text, vec![]);
        let mut st = egui::TextEdit::load_state(&ctx, id).unwrap();
        st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(3))));
        st.store(&ctx, id);

        // Ctrl+Space triggers ManualTrigger and consumes space.
        let input = egui::RawInput {
            events: vec![key(Key::Space, egui::Modifiers::CTRL), Event::Text(" ".into())],
            ..Default::default()
        };
        let mut act = KeyAction::None;
        let mut out = ctx.run_ui(input, |ui| {
            act = handle_keys(ui.ctx(), id, &mut text, &mut ac, &CFG, "\t", &mut None);
            ui.add(egui::TextEdit::multiline(&mut text).id(id).code_editor().lock_focus(true));
        });
        out.textures_delta.clear();
        assert_eq!(act, KeyAction::ManualTrigger);
        assert_eq!(text, "loc"); // Space was NOT inserted!

        // Populate popup.
        ac.refresh(&text, text.len(), None, None, &[], &CFG, true);
        assert!(ac.open);
        assert_eq!(ac.selected_item().unwrap().label, "local");

        // Down moves selection, Up moves back.
        let input = egui::RawInput {
            events: vec![key(Key::ArrowDown, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            act = handle_keys(ui.ctx(), id, &mut text, &mut ac, &CFG, "\t", &mut None);
        });
        out.textures_delta.clear();
        assert_eq!(act, KeyAction::Navigated);
        if ac.items.len() > 1 {
            assert_eq!(ac.selected, 1);
        }

        let input = egui::RawInput {
            events: vec![key(Key::ArrowUp, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            act = handle_keys(ui.ctx(), id, &mut text, &mut ac, &CFG, "\t", &mut None);
        });
        out.textures_delta.clear();
        assert_eq!(ac.selected, 0);

        // Tab accepts `local` and closes popup.
        let input = egui::RawInput {
            events: vec![key(Key::Tab, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            act = handle_keys(ui.ctx(), id, &mut text, &mut ac, &CFG, "\t", &mut None);
            ui.add(egui::TextEdit::multiline(&mut text).id(id).code_editor().lock_focus(true));
        });
        out.textures_delta.clear();
        assert_eq!(act, KeyAction::Accepted);
        assert_eq!(text, "local");
        assert!(!ac.open);

        // Escape dismisses open popup.
        ac.refresh(&text, text.len(), None, None, &[], &CFG, true);
        assert!(ac.open);
        let input = egui::RawInput {
            events: vec![key(Key::Escape, egui::Modifiers::NONE)],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            act = handle_keys(ui.ctx(), id, &mut text, &mut ac, &CFG, "\t", &mut None);
        });
        out.textures_delta.clear();
        assert_eq!(act, KeyAction::Dismissed);
        assert!(!ac.open);
    }

    #[test]
    fn plugin_items_and_chained_calls_and_popup_render_and_undo() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let hero = dom.insert(ws, InstanceBuilder::new("Part").with_name("HeroPart"));
        let _child = dom.insert(hero, InstanceBuilder::new("Decal").with_name("FaceDecal"));

        // `workspace:WaitForChild("HeroPart").` resolves to DOM Part + children.
        let wait_dot = complete_at(
            "local h = workspace:WaitForChild(\"HeroPart\")\nh.Face|",
            Some(&dom),
            None,
            &CFG,
            false,
        );
        assert_eq!(labels(&wait_dot).first().copied(), Some("FaceDecal"));

        // `:Clone()` preserves class, `:FindFirstChildOfClass("Humanoid")` resolves Humanoid,
        // `Touched:Connect(...)` resolves RBXScriptConnection.
        if api::get().is_some() {
            let cloned = complete_at(
                "local p = Instance.new(\"Part\")\nlocal c = p:Clone()\nc.Anch|",
                None,
                None,
                &CFG,
                false,
            );
            assert_eq!(labels(&cloned).first().copied(), Some("Anchored"));

            let hum = complete_at(
                "local m = Instance.new(\"Model\")\nlocal h = m:FindFirstChildOfClass(\"Humanoid\")\nh.Walk|",
                None,
                None,
                &CFG,
                false,
            );
            assert!(labels(&hum).contains(&"WalkSpeed"));

            let conn = complete_at(
                "local p = Instance.new(\"Part\")\nlocal c = p.Touched:Connect(function() end)\nc:Dis|",
                None,
                None,
                &CFG,
                false,
            );
            assert_eq!(labels(&conn).first().copied(), Some("Disconnect"));
        }

        // Plugin autocomplete items merge into popup alongside built-ins.
        let plugin = vec![("MyPluginMagic".to_string(), "MyPluginMagic".to_string())];
        let merged = complete("MyPl", 4, None, None, &plugin, &CFG, false);
        assert_eq!(labels(&merged).first().copied(), Some("MyPluginMagic"));

        // Popup UI renders cleanly and Ctrl+Z undoes accepted completion.
        let ctx = egui::Context::default();
        let id = egui::Id::new("ac_popup_undo_test");
        let mut text = "loc".to_string();
        let mut ac = State::default();
        let font = FontId::monospace(13.0);
        let colors = ThemeColors::default();
        let key = |k: Key, m: egui::Modifiers| Event::Key {
            key: k,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: m,
        };

        let step = |events: Vec<Event>, ac: &mut State, text: &mut String| {
            let input = egui::RawInput { events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                let _ = handle_keys(ui.ctx(), id, text, ac, &CFG, "\t", &mut None);
                let te = egui::TextEdit::multiline(text).id(id).code_editor().lock_focus(true).show(ui);
                let caret = te
                    .cursor_range
                    .map(|c| te.galley.pos_from_cursor(c.primary).translate(te.galley_pos.to_vec2()));
                if let Some(rect) = caret {
                    paint_inline_ghost(ui.painter(), text, rect, ac, &font, &colors);
                }
                let _ = show_popup(ui.ctx(), id, caret, ac, &font, &colors);
            });
            out.textures_delta.clear();
        };

        step(vec![], &mut ac, &mut text);
        ctx.memory_mut(|m| m.request_focus(id));
        let mut st = egui::TextEdit::load_state(&ctx, id).unwrap();
        st.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(3))));
        st.store(&ctx, id);
        step(vec![], &mut ac, &mut text);

        ac.refresh(&text, 3, None, None, &[], &CFG, false);
        assert!(ac.open);
        step(vec![], &mut ac, &mut text);
        assert!(ac.popup_rect.is_some());

        // Accept with Enter -> `"local"`.
        step(vec![key(Key::Enter, egui::Modifiers::NONE)], &mut ac, &mut text);
        assert_eq!(text, "local");
        assert!(!ac.open);

        // Ctrl+Z restores `"loc"`.
        step(vec![key(Key::Z, egui::Modifiers::COMMAND)], &mut ac, &mut text);
        assert_eq!(text, "loc");
    }

    #[test]
    fn canonical_method_beats_deprecated_alias_and_auto_inserts_parens() {
        let mut canonical = Item::new("GetChildren", ItemKind::Method, "Method · Instance");
        canonical.deprecated = false;
        let mut deprecated = Item::new("getChildren", ItemKind::Method, "Method · Instance");
        deprecated.deprecated = true;

        let ranked = filter_and_rank(vec![deprecated, canonical], "get");
        assert_eq!(ranked[0].label, "GetChildren");
        assert_eq!(ranked[1].label, "getChildren");

        // Zero-arg method places caret after `()`.
        let mut src = "workspace:get".to_string();
        let span = CompletionSpan {
            replace_start: 10,
            cursor: 13,
            word_end: 13,
            prefix: "get".into(),
        };
        let caret = apply_completion(&mut src, &span, &ranked[0], AcceptKey::Click, AcceptBehavior::Insert);
        assert_eq!(src, "workspace:GetChildren()");
        assert_eq!(caret, src.len());

        // Arg-taking function places caret inside `(|)`.
        let print_item = Item::new("print", ItemKind::Function, "print(...: any) -> ()");
        let mut src2 = "pri".to_string();
        let span2 = CompletionSpan {
            replace_start: 0,
            cursor: 3,
            word_end: 3,
            prefix: "pri".into(),
        };
        let caret2 = apply_completion(&mut src2, &span2, &print_item, AcceptKey::Click, AcceptBehavior::Insert);
        assert_eq!(src2, "print()");
        assert_eq!(caret2, "print(".len());

        // Already followed by `(` does not duplicate parens.
        let mut src3 = "pri(\"hi\")".to_string();
        let caret3 = apply_completion(&mut src3, &span2, &print_item, AcceptKey::Click, AcceptBehavior::Insert);
        assert_eq!(src3, "print(\"hi\")");
        assert_eq!(caret3, "print".len());
    }

    #[test]
    fn snippet_item_expands_with_indentation_and_tabstop_session() {
        let mut item = Item::new("lfn", ItemKind::Snippet, "Declare a local function");
        item.insert_text = "local function ${1:name}(${2:args})\n\t$0\nend".into();
        assert_eq!(item.kind.badge(), "sn");

        let mut text = "  lfn".to_string();
        let span = CompletionSpan {
            replace_start: 2,
            cursor: 5,
            word_end: 5,
            prefix: "lfn".into(),
        };
        let (sel, sess) = apply_completion_with_snippet(
            &mut text,
            &span,
            &item,
            AcceptKey::Tab,
            AcceptBehavior::Replace,
            "  ",
        );
        assert_eq!(text, "  local function name(args)\n    \n  end");
        assert_eq!(&text[sel.0..sel.1], "name");
        let mut sess = sess.expect("snippet session must be active");
        let (sel2, finished) = sess.advance().unwrap();
        assert!(!finished);
        assert_eq!(&text[sel2.0..sel2.1], "args");
        let (_, finished2) = sess.advance().unwrap();
        assert!(finished2);
    }

    #[test]
    fn completes_const_bindings_vector_library_and_interpolated_expressions() {
        let src = concat!(
            "const TAG_NAME = \"hi\"\n",
            "const self2: (...any) -> ...any = debug.info\n",
            "const function helper<T>(x: T)\n",
            "    return x\n",
            "end\n",
            "local s = `prefix {TAG_|}`\n",
        );
        let items = complete_at(src, None, None, &CFG, true);
        let names = labels(&items);
        assert!(
            names.contains(&"TAG_NAME"),
            "expected const TAG_NAME inside backtick interpolation, got: {names:?}"
        );

        let src_self2 = concat!(
            "const self2: (...any) -> ...any = debug.info\n",
            "sel|",
        );
        let items2 = complete_at(src_self2, None, None, &CFG, true);
        let names2 = labels(&items2);
        assert!(
            names2.contains(&"self2"),
            "expected typed const self2 in completions, got: {names2:?}"
        );

        let src_vec = "local v = vector.|";
        let items_vec = complete_at(src_vec, None, None, &CFG, false);
        let names_vec = labels(&items_vec);
        assert!(
            names_vec.contains(&"create") && names_vec.contains(&"magnitude"),
            "expected vector library members, got: {names_vec:?}"
        );
    }

    #[test]
    fn require_module_script_exports_nested_tables_oop_and_types() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let rs = dom.insert(
            root,
            InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"),
        );
        let modules = dom.insert(rs, InstanceBuilder::new("Folder").with_name("modules"));

        let state_src = concat!(
            "export type StunState = { Duration: number }\n",
            "type PrivateState = { Internal: boolean }\n",
            "local stateModule = {}\n",
            "stateModule.DefaultDuration = 1.5\n",
            "stateModule.Config = {\n",
            "\tMaxStacks = 3,\n",
            "}\n",
            "-- Applies a stun effect to a character\n",
            "function stateModule.createStun(chr, duration)\n",
            "end\n",
            "stateModule.clearStun = function(chr)\n",
            "end\n",
            "function stateModule:ApplyAll(chr)\n",
            "end\n",
            "return stateModule\n",
        );
        let _state_mod = dom.insert(
            modules,
            InstanceBuilder::new("ModuleScript")
                .with_name("stateModule")
                .with_property("Source", Variant::String(state_src.to_string())),
        );

        let enemy_src = concat!(
            "local Enemy = {}\n",
            "Enemy.__index = Enemy\n",
            "function Enemy.new(name: string)\n",
            "\tlocal self = setmetatable({}, Enemy)\n",
            "\tself.Name = name\n",
            "\tself.Health = 100\n",
            "\treturn self\n",
            "end\n",
            "function Enemy:TakeDamage(amount: number)\n",
            "\tself.Health -= amount\n",
            "end\n",
            "return Enemy\n",
        );
        let _enemy_mod = dom.insert(
            modules,
            InstanceBuilder::new("ModuleScript")
                .with_name("Enemy")
                .with_property("Source", Variant::String(enemy_src.to_string())),
        );

        let inline_lit_src = concat!(
            "return {\n",
            "\tping = function(x) return x end,\n",
            "\t[\"special key\"] = 42,\n",
            "}\n",
        );
        let _lit_mod = dom.insert(
            modules,
            InstanceBuilder::new("ModuleScript")
                .with_name("InlineMod")
                .with_property("Source", Variant::String(inline_lit_src.to_string())),
        );

        let caller_script = dom.insert(
            modules,
            InstanceBuilder::new("Script").with_name("server"),
        );

        // 1. Exact Discord user scenario:
        //    `local replicatedStorage = game:GetService("ReplicatedStorage")`
        //    `local stateModule = require(replicatedStorage.modules.stateModule)`
        //    `stateModule.|`
        let src = concat!(
            "local replicatedStorage = game:GetService(\"ReplicatedStorage\")\n",
            "local stateModule = require(replicatedStorage.modules.stateModule)\n",
            "stateModule.|",
        );
        let res = complete_at(src, Some(&dom), Some(caller_script), &CFG, false);
        let items = &res.as_ref().unwrap().1;
        let names = labels(&res);
        assert!(names.contains(&"createStun"), "{names:?}");
        assert!(names.contains(&"clearStun"), "{names:?}");
        assert!(names.contains(&"DefaultDuration"), "{names:?}");
        assert!(names.contains(&"Config"), "{names:?}");
        assert!(names.contains(&"ApplyAll"), "{names:?}");
        // Doc comment attached to `createStun`.
        let stun_item = items.iter().find(|i| i.label == "createStun").unwrap();
        assert!(
            stun_item.detail.contains("Applies a stun effect"),
            "expected doc comment in detail, got: {}",
            stun_item.detail
        );
        // Dot-to-colon conversion for `ApplyAll` method on `.`.
        let apply_item = items.iter().find(|i| i.label == "ApplyAll").unwrap();
        assert_eq!(apply_item.insert_text, ":ApplyAll");
        assert!(apply_item.replace_start.is_some());

        // 2. Nested table exported from ModuleScript: `stateModule.Config.|`
        let nested_src = concat!(
            "local replicatedStorage = game:GetService(\"ReplicatedStorage\")\n",
            "local stateModule = require(replicatedStorage.modules.stateModule)\n",
            "stateModule.Config.|",
        );
        let nested_res = complete_at(nested_src, Some(&dom), Some(caller_script), &CFG, false);
        assert!(labels(&nested_res).contains(&"MaxStacks"), "{:?}", labels(&nested_res));

        // 3. Inline chained require: `require(script.Parent.stateModule).|`
        let inline_req = complete_at(
            "require(script.Parent.stateModule).create|",
            Some(&dom),
            Some(caller_script),
            &CFG,
            false,
        );
        assert_eq!(labels(&inline_req).first().copied(), Some("createStun"));

        // 4. String-path require: `local s = require("./stateModule")\ns.|`
        let str_req = complete_at(
            "local s = require(\"./stateModule\")\ns.create|",
            Some(&dom),
            Some(caller_script),
            &CFG,
            false,
        );
        assert_eq!(labels(&str_req).first().copied(), Some("createStun"));

        // 5. ModuleScript returning inline table literal + bracket key rewrite for `"special key"`.
        let lit_res = complete_at(
            "local m = require(\"./InlineMod\")\nm.|",
            Some(&dom),
            Some(caller_script),
            &CFG,
            false,
        );
        let lit_names = labels(&lit_res);
        assert!(lit_names.contains(&"ping"), "{lit_names:?}");
        assert!(lit_names.contains(&"special key"), "{lit_names:?}");
        let special = lit_res.as_ref().unwrap().1.iter().find(|i| i.label == "special key").unwrap();
        assert_eq!(special.insert_text, "[\"special key\"]");

        // 6. OOP ModuleScript constructor + metatable `__index` inheritance!
        let oop_src = concat!(
            "local Enemy = require(\"./Enemy\")\n",
            "local e = Enemy.new(\"Goblin\")\n",
            "e.|",
        );
        let oop_dot = complete_at(oop_src, Some(&dom), Some(caller_script), &CFG, false);
        let oop_names = labels(&oop_dot);
        assert!(oop_names.contains(&"Health"), "{oop_names:?}");
        assert!(oop_names.contains(&"Name"), "{oop_names:?}");
        assert!(oop_names.contains(&"TakeDamage"), "{oop_names:?}");

        let oop_col = complete_at(
            "local Enemy = require(\"./Enemy\")\nlocal e = Enemy.new(\"Goblin\")\ne:Take|",
            Some(&dom),
            Some(caller_script),
            &CFG,
            false,
        );
        assert_eq!(labels(&oop_col).first().copied(), Some("TakeDamage"));

        // 7. Module exported types (`local x: stateModule.|`) only lists `export type`.
        let mod_ty = complete_at(
            "local stateModule = require(\"./stateModule\")\nlocal x: stateModule.|",
            Some(&dom),
            Some(caller_script),
            &CFG,
            false,
        );
        let mod_ty_names = labels(&mod_ty);
        assert!(mod_ty_names.contains(&"StunState"), "{mod_ty_names:?}");
        assert!(!mod_ty_names.contains(&"PrivateState"), "{mod_ty_names:?}");
    }

    #[test]
    fn cyclic_require_does_not_loop() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let rs = dom.insert(
            root,
            InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"),
        );
        let a = dom.insert(
            rs,
            InstanceBuilder::new("ModuleScript")
                .with_name("ModA")
                .with_property("Source", Variant::String("local B = require('./ModB')\nreturn B".into())),
        );
        let _b = dom.insert(
            rs,
            InstanceBuilder::new("ModuleScript")
                .with_name("ModB")
                .with_property("Source", Variant::String("local A = require('./ModA')\nreturn A".into())),
        );
        // Must terminate cleanly without stack overflow.
        let _ = complete_at(
            "local m = require('./ModB')\nm.|",
            Some(&dom),
            Some(a),
            &CFG,
            false,
        );
    }

    #[test]
    fn roblox_string_completions_and_bracket_rewrites() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut attrs = rbx_dom_weak::types::Attributes::new();
        attrs.insert("MaxHealth".to_string(), Variant::Float64(100.0));
        attrs.insert("TeamTag".to_string(), Variant::String("Blue".to_string()));
        let part = dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Hero Part")
                .with_property("Attributes", Variant::Attributes(attrs)),
        );
        let _child = dom.insert(part, InstanceBuilder::new("PointLight").with_name("GlowLight"));
        let script = dom.insert(ws, InstanceBuilder::new("Script").with_name("Main"));
        let _mod_s = dom.insert(ws, InstanceBuilder::new("ModuleScript").with_name("Util"));

        // 1. Non-identifier DOM child on `.` rewrites `.` -> `["Hero Part"]`.
        let ws_dot = complete_at("workspace.Hero|", Some(&dom), Some(script), &CFG, false);
        let (ws_span, ws_items) = ws_dot.as_ref().unwrap();
        let hp = ws_items.iter().find(|i| i.label == "Hero Part").expect("Hero Part should complete");
        assert_eq!(hp.insert_text, "[\"Hero Part\"]");
        let mut txt = "workspace.Hero".to_string();
        apply_completion(&mut txt, ws_span, hp, AcceptKey::Tab, AcceptBehavior::Replace);
        assert_eq!(txt, "workspace[\"Hero Part\"]");

        // 2. Bracket string key indexing `workspace["|"]`.
        let brk = complete_at("workspace[\"Hero|\"]", Some(&dom), Some(script), &CFG, false);
        assert_eq!(labels(&brk).first().copied(), Some("Hero Part"));

        // 3. `:FindFirstChild("|")` / `:WaitForChild("|")` child names.
        let ffc = complete_at(
            "local h = workspace[\"Hero Part\"]\nh:FindFirstChild(\"Glow|\")",
            Some(&dom),
            Some(script),
            &CFG,
            false,
        );
        assert_eq!(labels(&ffc).first().copied(), Some("GlowLight"));

        // 4. `:GetAttribute("|")` / `:SetAttribute("|")` / `:GetAttributeChangedSignal("|")`.
        let attr = complete_at(
            "local h = workspace:WaitForChild(\"Hero Part\")\nh:GetAttribute(\"Max|\")",
            Some(&dom),
            Some(script),
            &CFG,
            false,
        );
        assert_eq!(labels(&attr).first().copied(), Some("MaxHealth"));

        // 5. `:GetPropertyChangedSignal("|")`.
        let prop_sig = complete_at(
            "local p = Instance.new(\"Part\")\np:GetPropertyChangedSignal(\"Anch|\")",
            Some(&dom),
            Some(script),
            &CFG,
            false,
        );
        if api::get().is_some() {
            assert_eq!(labels(&prop_sig).first().copied(), Some("Anchored"));
        }

        // 6. `BrickColor.new("|")`.
        let bc = complete_at("local c = BrickColor.new(\"Bright r|\")", None, None, &CFG, false);
        assert!(labels(&bc).contains(&"Bright red"), "{:?}", labels(&bc));

        // 7. String-path `require("./|")`.
        let req_path = complete_at("local u = require(\"./Ut|\")", Some(&dom), Some(script), &CFG, false);
        assert_eq!(labels(&req_path).first().copied(), Some("Util"));
    }

    #[test]
    fn hotcomments_callback_autofill_loops_and_string_unions() {
        // 1. Hotcomment directives `--!`.
        let hc = complete_at("--!str|", None, None, &CFG, false);
        assert_eq!(labels(&hc).first().copied(), Some("strict"));
        // Regular comments still do not autocomplete.
        assert!(complete_at("-- str|", None, None, &CFG, true).is_none());

        // 2. Callback autofill inside `:Connect(|)`.
        if api::get().is_some() {
            let cb = complete_at(
                "local p = Instance.new(\"Part\")\np.Touched:Connect(|)",
                None,
                None,
                &CFG,
                false,
            );
            let cb_items = &cb.as_ref().unwrap().1;
            assert!(
                cb_items
                    .first()
                    .is_some_and(|i| i.label.contains("function(otherPart: BasePart)")),
                "{cb_items:?}"
            );
        }

        // 3. `for _, v in Players:GetPlayers()` loop variable type inference.
        if api::get().is_some() {
            let lp = complete_at(
                "local Players = game:GetService(\"Players\")\nfor _, p in Players:GetPlayers() do\n\tp.User|\nend",
                None,
                None,
                &CFG,
                false,
            );
            assert!(labels(&lp).contains(&"UserId"), "{:?}", labels(&lp));
        }

        // 4. Local function return type propagation.
        if api::get().is_some() {
            let ret = complete_at(
                "local function makePart(): BasePart\n\treturn Instance.new(\"Part\")\nend\nlocal p = makePart()\np.Anch|",
                None,
                None,
                &CFG,
                false,
            );
            assert_eq!(labels(&ret).first().copied(), Some("Anchored"));
        }

        // 5. String-singleton union & typed table literal keys.
        let su_src = "type Mode = \"fast\" | \"slow\"\nlocal m: Mode = \"fa\"";
        let su_at = su_src.len() - 1;
        let su = complete(su_src, su_at, None, None, &[], &CFG, false);
        assert_eq!(labels(&su).first().copied(), Some("fast"));

        let su_inline_src = "local m: \"fast\" | \"slow\" = \"sl\"";
        let su_inline = complete(su_inline_src, su_inline_src.len() - 1, None, None, &[], &CFG, false);
        assert_eq!(labels(&su_inline).first().copied(), Some("slow"));

        let tk = complete_at(
            "type Config = { Speed: number, Enabled: boolean }\nlocal cfg: Config = { Sp| }",
            None,
            None,
            &CFG,
            false,
        );
        assert_eq!(labels(&tk).first().copied(), Some("Speed"));
    }
}
