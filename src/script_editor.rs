//! Script editor tabs: Luau syntax highlighting, line numbers and a live
//! compile check that underlines the line of the first syntax error.

use std::collections::HashMap;
use std::sync::Arc;
use rustudio_core::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText, Stroke};
use rbx_dom_weak::types::{Ref, Variant};

use crate::app::Editor;

pub mod analysis;
mod autocomplete;
pub mod code_assist;
pub mod color_swatches;
pub mod decor;
pub mod edit_ops;
mod indent;
mod pairs;
pub mod snippets;
pub mod web_dom;
use rustudio_engine::runtime;
use rustudio_engine::theme;

/// Frame-keyed temp flag in `egui::Context::data` set whenever Rustudio renders
/// its own script-editor bottom toolbar above the soft keyboard (so iOS/iPadOS
/// hides its native `inputAccessoryView` / `inputAssistantItem`).
pub(crate) const SCRIPT_CUSTOM_ACCESSORY_FRAME_KEY: &str = "script_custom_accessory_frame";

/// Frame-keyed temp flag in `egui::Context::data` set whenever the Script Editor
/// intentionally suppresses the soft keyboard while keeping focus & selection
/// (e.g. Text Select mode or immediately after turning Text Select mode off).
pub(crate) const SCRIPT_IME_SUPPRESSED_FRAME_KEY: &str = "script_ime_suppressed_frame";

/// Splits a script editor's available rect into `(editor_rect, toolbar_rect)`
/// so the unified script quick-action bar (`Undo/Redo + Tab/()/{}/""/=/:/local/end
/// + All/Copy/Cut/Paste + Keyboard toggle`) docks flush at the bottom right
/// above the soft keyboard on phones and tablets in both portrait and landscape.
pub(crate) fn script_bottom_toolbar_split(avail: egui::Rect) -> (egui::Rect, egui::Rect) {
    let target_h = 44.0_f32;
    let toolbar_h = if avail.height() < 130.0 {
        (avail.height() * 0.34).clamp(32.0, target_h)
    } else {
        target_h
    };
    let sep_y = (avail.max.y - toolbar_h).max(avail.min.y + 44.0);
    let editor_rect = egui::Rect::from_min_max(avail.min, egui::pos2(avail.max.x, sep_y));
    let toolbar_rect = egui::Rect::from_min_max(egui::pos2(avail.min.x, sep_y), avail.max);
    (editor_rect, toolbar_rect)
}

/// Tracks concurrent two-finger select + scroll in touch Text Select mode:
/// Finger 1 anchors/drags the text selection inside `code_rect`, while Finger 2
/// scrolls the code viewport (including repeated lift/re-touch ratchet scrolls).
#[derive(Default, Clone, Debug)]
struct TouchSelectScrollState {
    select_touch: Option<(egui::TouchId, egui::Pos2)>,
    scroll_touch: Option<(egui::TouchId, egui::Pos2)>,
}

impl TouchSelectScrollState {
    fn reset(&mut self) {
        self.select_touch = None;
        self.scroll_touch = None;
    }

    fn update(
        &mut self,
        touch_events: &[(egui::TouchId, egui::TouchPhase, egui::Pos2)],
        any_touches: bool,
        code_rect: egui::Rect,
        scroll_start_rect: egui::Rect,
        on_overlay: impl Fn(egui::Pos2) -> bool,
    ) -> (egui::Vec2, Option<egui::Pos2>) {
        if touch_events.is_empty() {
            if !any_touches {
                self.reset();
            }
            return (egui::Vec2::ZERO, self.select_touch.map(|(_, p)| p));
        }

        let mut scroll_delta = egui::Vec2::ZERO;
        for &(id, phase, pos) in touch_events {
            match phase {
                egui::TouchPhase::Start => {
                    if self.select_touch.is_none()
                        && self.scroll_touch.is_none_or(|(scid, _)| scid != id)
                    {
                        if code_rect.contains(pos) && !on_overlay(pos) {
                            self.select_touch = Some((id, pos));
                        }
                    } else if self.select_touch.is_some_and(|(sid, _)| sid != id)
                        && self.scroll_touch.is_none()
                    {
                        if scroll_start_rect.contains(pos) && !on_overlay(pos) {
                            self.scroll_touch = Some((id, pos));
                        }
                    }
                }
                egui::TouchPhase::Move => {
                    if self.select_touch.is_some_and(|(sid, _)| sid == id) {
                        self.select_touch = Some((id, pos));
                    } else if let Some((scid, last)) = self.scroll_touch {
                        if scid == id {
                            scroll_delta += pos - last;
                            self.scroll_touch = Some((id, pos));
                        }
                    }
                }
                egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                    if self.select_touch.is_some_and(|(sid, _)| sid == id) {
                        self.select_touch = None;
                    }
                    if self.scroll_touch.is_some_and(|(scid, _)| scid == id) {
                        self.scroll_touch = None;
                    }
                }
            }
        }
        (scroll_delta, self.select_touch.map(|(_, p)| p))
    }
}

const KEYWORDS: &[&str] = &[
    "and", "break", "continue", "do", "else", "elseif", "end", "for",
    "function", "if", "in", "local", "not", "or", "repeat", "return", "then",
    "until", "while",
];

const BOOL_NIL: &[&str] = &["true", "false", "nil"];

const TYPE_KEYWORDS: &[&str] = &["type", "export"];

const GLOBALS: &[&str] = &[
    "game",
    "workspace",
    "Workspace",
    "script",
    "Instance",
    "Vector3",
    "Vector2",
    "CFrame",
    "Color3",
    "BrickColor",
    "UDim",
    "UDim2",
    "Enum",
    "task",
    "print",
    "warn",
    "error",
    "require",
    "typeof",
    "type",
    "math",
    "string",
    "table",
    "pcall",
    "xpcall",
    "pairs",
    "ipairs",
    "next",
    "select",
    "tostring",
    "tonumber",
    "setmetatable",
    "getmetatable",
    "assert",
    "wait",
    "spawn",
    "delay",
    "tick",
    "time",
    "coroutine",
    "buffer",
    "vector",
    "bit32",
    "utf8",
    "os",
    "debug",
    "self",
    "shared",
    "_G",
    "rawget",
    "rawset",
    "rawequal",
    "unpack",
];

fn prev_sig_tok<'a>(src: &'a str, out: &[(std::ops::Range<usize>, Tok)]) -> Option<(&'a str, Tok)> {
    for (r, t) in out.iter().rev() {
        if *t == Tok::Comment {
            continue;
        }
        let s = &src[r.clone()];
        if *t == Tok::Plain && s.trim().is_empty() {
            continue;
        }
        return Some((s, *t));
    }
    None
}

/// Returns `true` when `const` at `..end` is used as Luau's contextual
/// declaration keyword (`const x = ...`, `const function f()`, `export const ...`,
/// `if const x = ...`, `while const x = ...`) rather than as an identifier.
fn is_const_keyword(src: &str, out: &[(std::ops::Range<usize>, Tok)], end: usize) -> bool {
    if let Some((prev, _)) = prev_sig_tok(src, out) {
        if matches!(
            prev,
            "." | ":" | "=" | "," | "(" | "[" | "{" | "+" | "-" | "*" | "/" | "%" | "^" | "#"
                | "~" | "<" | ">" | "return" | "not" | "and" | "or" | "local" | "function"
                | "for" | "until" | "in" | "const"
        ) {
            return false;
        }
    }
    let b = src.as_bytes();
    let mut n = end;
    while n < b.len() && matches!(b[n], b' ' | b'\t') {
        n += 1;
    }
    if n >= b.len() || !(b[n].is_ascii_alphabetic() || b[n] == b'_') {
        return false;
    }
    let ns = n;
    while n < b.len() && (b[n].is_ascii_alphanumeric() || b[n] == b'_') {
        n += 1;
    }
    let next_word = &src[ns..n];
    if next_word == "function" {
        return true;
    }
    !matches!(
        next_word,
        "and" | "break" | "do" | "else" | "elseif" | "end" | "false" | "for"
            | "if" | "in" | "local" | "nil" | "not" | "or" | "repeat" | "return"
            | "then" | "true" | "until" | "while"
    )
}

fn scan_backtick_coarse(
    src: &str,
    mut i: usize,
    seg_start: usize,
    out: &mut Vec<(std::ops::Range<usize>, Tok)>,
    interp_depths: &mut Vec<usize>,
) -> usize {
    let b = src.as_bytes();
    while i < b.len() && b[i] != b'`' && b[i] != b'\n' {
        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
            let next_len = src[i + 1..].chars().next().map_or(0, char::len_utf8);
            i += 1 + next_len;
        } else if b[i] == b'{' {
            if i > seg_start {
                out.push((seg_start..i, Tok::Str));
            }
            out.push((i..i + 1, Tok::Op));
            interp_depths.push(0);
            return i + 1;
        } else {
            i += 1;
        }
    }
    if i < b.len() && b[i] == b'`' {
        i += 1;
    }
    if i > seg_start {
        out.push((seg_start..i, Tok::Str));
    }
    i
}

fn scan_backtick_highlight(
    src: &str,
    mut i: usize,
    mut seg_start: usize,
    out: &mut Vec<(std::ops::Range<usize>, Tok)>,
    interp_depths: &mut Vec<usize>,
) -> usize {
    let b = src.as_bytes();
    while i < b.len() && b[i] != b'`' && b[i] != b'\n' {
        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
            if i > seg_start {
                out.push((seg_start..i, Tok::Str));
            }
            let esc_start = i;
            let esc_end = match b[i + 1] {
                b'x' => (i + 4).min(b.len()),
                b'u' if b.get(i + 2) == Some(&b'{') => src[i + 3..]
                    .find('}')
                    .map(|p| (i + 3 + p + 1).min(b.len()))
                    .unwrap_or((i + 2).min(b.len())),
                d if d.is_ascii_digit() => {
                    let mut k = i + 2;
                    while k < b.len() && k < i + 4 && b[k].is_ascii_digit() {
                        k += 1;
                    }
                    k
                }
                _ => {
                    let next_len = src[i + 1..].chars().next().map_or(1, char::len_utf8);
                    (i + 1 + next_len).min(b.len())
                }
            };
            let esc_end = snap_char_boundary(src, esc_end);
            out.push((esc_start..esc_end, Tok::StringEscape));
            i = esc_end;
            seg_start = i;
        } else if b[i] == b'{' {
            if i > seg_start {
                out.push((seg_start..i, Tok::Str));
            }
            out.push((i..i + 1, Tok::Bracket));
            interp_depths.push(0);
            return i + 1;
        } else {
            i += 1;
        }
    }
    if i < b.len() && b[i] == b'`' {
        i += 1;
    }
    if i > seg_start {
        out.push((seg_start..i, Tok::Str));
    }
    i
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Plain,
    Keyword,
    BoolNil,
    TypeKeyword,
    Global,
    FunctionCall,
    MethodCall,
    Property,
    SelfVar,
    Str,
    StringEscape,
    Num,
    Comment,
    Op,
    Bracket,
    TypeAnnotation,
}

/// Coarse syntactic tokenizer for `indent`, `pairs`, `decor`, `autocomplete`, and `analysis`.
/// Keeps string literals intact as single `Tok::Str` spans (splitting backtick
/// interpolated strings around `{...}` expressions) and uses coarse
/// `Keyword`/`Op`/`Plain`/`Global`.
fn tokenize(src: &str) -> Vec<(std::ops::Range<usize>, Tok)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut interp_depths: Vec<usize> = Vec::new();
    let long_bracket = |at: usize| -> Option<usize> {
        if b.get(at) != Some(&b'[') {
            return None;
        }
        let mut j = at + 1;
        let mut level = 0;
        while b.get(j) == Some(&b'=') {
            level += 1;
            j += 1;
        }
        if b.get(j) != Some(&b'[') {
            return None;
        }
        let close: String = format!("]{}]", "=".repeat(level));
        Some(
            src[j + 1..]
                .find(&close)
                .map(|p| j + 1 + p + close.len())
                .unwrap_or(src.len()),
        )
    };
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            i = long_bracket(i + 2)
                .unwrap_or_else(|| src[i..].find('\n').map(|p| i + p).unwrap_or(src.len()));
            out.push((start..i, Tok::Comment));
        } else if c == b'`' {
            i = scan_backtick_coarse(src, i + 1, start, &mut out, &mut interp_depths);
        } else if c == b'"' || c == b'\'' {
            i += 1;
            while i < b.len() && b[i] != c && b[i] != b'\n' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            out.push((start..i, Tok::Str));
        } else if let Some(end) = (c == b'[').then(|| long_bracket(i)).flatten() {
            i = end;
            out.push((start..i, Tok::Str));
        } else if c.is_ascii_digit()
            || (c == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            out.push((start..i, Tok::Num));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &src[start..i];
            let after_dot = start > 0 && (b[start - 1] == b'.' || b[start - 1] == b':');
            let is_contextual_kw = matches!(word, "continue" | "type" | "export");
            let next_non_ws = {
                let mut k = i;
                while k < b.len() && matches!(b[k], b' ' | b'\t') {
                    k += 1;
                }
                b.get(k).copied()
            };
            let t = if word == "const" && !after_dot && is_const_keyword(src, &out, i) {
                Tok::Keyword
            } else if word == "type" && !after_dot && next_non_ws == Some(b'(') {
                Tok::Global
            } else if is_contextual_kw && after_dot {
                Tok::Plain
            } else if KEYWORDS.contains(&word) || BOOL_NIL.contains(&word) || TYPE_KEYWORDS.contains(&word) {
                Tok::Keyword
            } else if GLOBALS.contains(&word) && !after_dot {
                Tok::Global
            } else {
                Tok::Plain
            };
            out.push((start..i, t));
        } else if c == b'{' {
            if let Some(d) = interp_depths.last_mut() {
                *d += 1;
            }
            i += 1;
            out.push((start..i, Tok::Op));
        } else if c == b'}' {
            i += 1;
            out.push((start..i, Tok::Op));
            if let Some(d) = interp_depths.last_mut() {
                if *d > 0 {
                    *d -= 1;
                } else {
                    interp_depths.pop();
                    i = scan_backtick_coarse(src, i, i, &mut out, &mut interp_depths);
                }
            }
        } else if c.is_ascii_punctuation() {
            i += 1;
            out.push((start..i, Tok::Op));
        } else {
            i += 1;
            while i < b.len() && !src.is_char_boundary(i) {
                i += 1;
            }
            out.push((start..i, Tok::Plain));
        }
    }
    out
}

/// Lexical multiline state at a line boundary (`--[=*[` block comment or `[=*[` long string).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum MultilineState {
    Normal,
    LongComment(usize),
    LongString(usize),
}

const HIGHLIGHT_CHUNK_LINES: usize = 64;
const HIGHLIGHT_OVERSCAN_LINES: usize = 100;

/// If `b[at..]` starts with `[=*[`, returns `Some((level, content_start))`.
fn long_bracket_open(b: &[u8], at: usize) -> Option<(usize, usize)> {
    if b.get(at) != Some(&b'[') {
        return None;
    }
    let mut j = at + 1;
    let mut level = 0;
    while b.get(j) == Some(&b'=') {
        level += 1;
        j += 1;
    }
    if b.get(j) == Some(&b'[') {
        Some((level, j + 1))
    } else {
        None
    }
}

/// If `b[at..]` starts with `]=*]` matching `level`, returns `Some(after_close)`.
fn long_bracket_close_at(b: &[u8], at: usize, level: usize) -> Option<usize> {
    if b.get(at) != Some(&b']') {
        return None;
    }
    let close_bracket = at + 1 + level;
    if close_bracket >= b.len() || b[close_bracket] != b']' {
        return None;
    }
    if b[at + 1..close_bracket].iter().all(|&c| c == b'=') {
        Some(close_bracket + 1)
    } else {
        None
    }
}

/// Finds the byte offset immediately after `]=*]` matching `level` within `src[from..end]`.
fn find_long_close(src: &str, from: usize, end: usize, level: usize) -> Option<usize> {
    let slice = &src[from..end];
    match level {
        0 => slice.find("]]").map(|p| from + p + 2),
        1 => slice.find("]=]").map(|p| from + p + 3),
        _ => {
            let close = format!("]{}]", "=".repeat(level));
            slice.find(&close).map(|p| from + p + close.len())
        }
    }
}

fn scan_backtick_for_multiline(b: &[u8], mut i: usize, interp_depths: &mut Vec<usize>) -> usize {
    while i < b.len() && b[i] != b'\n' {
        if b[i] == b'`' {
            return i + 1;
        } else if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
            i += 2;
        } else if b[i] == b'{' {
            interp_depths.push(0);
            return i + 1;
        } else {
            i += 1;
        }
    }
    i
}

/// Fast single-pass scan of `slice` returning the resulting [`MultilineState`] at the end.
fn advance_multiline_state(slice: &str, mut state: MultilineState) -> MultilineState {
    let b = slice.as_bytes();
    let mut interp_depths: Vec<usize> = Vec::new();
    let mut i = 0usize;
    while i < b.len() {
        match state {
            MultilineState::LongComment(level) | MultilineState::LongString(level) => {
                if let Some(after) = long_bracket_close_at(b, i, level) {
                    i = after;
                    state = MultilineState::Normal;
                } else {
                    i += 1;
                }
            }
            MultilineState::Normal => {
                let c = b[i];
                if c == b'-' && b.get(i + 1) == Some(&b'-') {
                    if let Some((level, next_i)) = long_bracket_open(b, i + 2) {
                        i = next_i;
                        state = MultilineState::LongComment(level);
                    } else {
                        i += 2;
                        while i < b.len() && b[i] != b'\n' {
                            i += 1;
                        }
                    }
                } else if c == b'[' {
                    if let Some((level, next_i)) = long_bracket_open(b, i) {
                        i = next_i;
                        state = MultilineState::LongString(level);
                    } else {
                        i += 1;
                    }
                } else if c == b'"' || c == b'\'' {
                    i += 1;
                    while i < b.len() && b[i] != c && b[i] != b'\n' {
                        if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    if i < b.len() && b[i] == c {
                        i += 1;
                    }
                } else if c == b'`' {
                    i = scan_backtick_for_multiline(b, i + 1, &mut interp_depths);
                } else if c == b'{' {
                    if let Some(d) = interp_depths.last_mut() {
                        *d += 1;
                    }
                    i += 1;
                } else if c == b'}' {
                    i += 1;
                    if let Some(d) = interp_depths.last_mut() {
                        if *d > 0 {
                            *d -= 1;
                        } else {
                            interp_depths.pop();
                            i = scan_backtick_for_multiline(b, i, &mut interp_depths);
                        }
                    }
                } else {
                    i += 1;
                }
            }
        }
    }
    state
}

/// Cached line-start offsets and [`MultilineState`] at every
/// `HIGHLIGHT_CHUNK_LINES`-line boundary for fast viewport-windowed highlighting
/// of large scripts.
#[derive(Debug, Clone)]
struct MultilineIndex {
    text_len: usize,
    text_hash: u64,
    line_starts: Vec<usize>,
    chunk_states: Vec<MultilineState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HighlightWindow {
    start_line: usize,
    end_line: usize,
    start_byte: usize,
    end_byte: usize,
    init_state: MultilineState,
}

impl MultilineIndex {
    fn build(src: &str, text_hash: u64) -> Self {
        let b = src.as_bytes();
        let mut line_starts = Vec::with_capacity((b.len() / 32).max(16));
        line_starts.push(0);
        let mut chunk_states =
            Vec::with_capacity((b.len() / (32 * HIGHLIGHT_CHUNK_LINES)).max(4));
        chunk_states.push(MultilineState::Normal);

        let mut line_idx = 0usize;
        let mut state = MultilineState::Normal;
        let mut interp_depths: Vec<usize> = Vec::new();
        let mut i = 0usize;

        while i < b.len() {
            match state {
                MultilineState::LongComment(level) | MultilineState::LongString(level) => {
                    if b[i] == b'\n' {
                        i += 1;
                        line_idx += 1;
                        line_starts.push(i);
                        if line_idx % HIGHLIGHT_CHUNK_LINES == 0 {
                            chunk_states.push(state);
                        }
                    } else if let Some(after) = long_bracket_close_at(b, i, level) {
                        i = after;
                        state = MultilineState::Normal;
                    } else {
                        i += 1;
                    }
                }
                MultilineState::Normal => {
                    let c = b[i];
                    if c == b'\n' {
                        i += 1;
                        line_idx += 1;
                        line_starts.push(i);
                        if line_idx % HIGHLIGHT_CHUNK_LINES == 0 {
                            chunk_states.push(state);
                        }
                    } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
                        if let Some((level, next_i)) = long_bracket_open(b, i + 2) {
                            i = next_i;
                            state = MultilineState::LongComment(level);
                        } else {
                            i += 2;
                            while i < b.len() && b[i] != b'\n' {
                                i += 1;
                            }
                        }
                    } else if c == b'[' {
                        if let Some((level, next_i)) = long_bracket_open(b, i) {
                            i = next_i;
                            state = MultilineState::LongString(level);
                        } else {
                            i += 1;
                        }
                    } else if c == b'"' || c == b'\'' {
                        i += 1;
                        while i < b.len() && b[i] != c && b[i] != b'\n' {
                            if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
                                i += 2;
                            } else {
                                i += 1;
                            }
                        }
                        if i < b.len() && b[i] == c {
                            i += 1;
                        }
                    } else if c == b'`' {
                        i = scan_backtick_for_multiline(b, i + 1, &mut interp_depths);
                    } else if c == b'{' {
                        if let Some(d) = interp_depths.last_mut() {
                            *d += 1;
                        }
                        i += 1;
                    } else if c == b'}' {
                        i += 1;
                        if let Some(d) = interp_depths.last_mut() {
                            if *d > 0 {
                                *d -= 1;
                            } else {
                                interp_depths.pop();
                                i = scan_backtick_for_multiline(b, i, &mut interp_depths);
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }

        Self {
            text_len: src.len(),
            text_hash,
            line_starts,
            chunk_states,
        }
    }

    fn window_for_viewport(
        &self,
        src_len: usize,
        scroll_y: f32,
        viewport_h: f32,
        row_h: f32,
    ) -> HighlightWindow {
        let total_lines = self.line_starts.len().max(1);
        let eff_row_h = row_h.max(1.0);
        let first_vis = (scroll_y.max(0.0) / eff_row_h).floor() as usize;
        let vis_lines = ((viewport_h.max(eff_row_h) / eff_row_h).ceil() as usize).max(1);
        let raw_start = first_vis.saturating_sub(HIGHLIGHT_OVERSCAN_LINES);
        let raw_end = (first_vis + vis_lines + HIGHLIGHT_OVERSCAN_LINES).min(total_lines);
        let start_line = ((raw_start / HIGHLIGHT_CHUNK_LINES) * HIGHLIGHT_CHUNK_LINES)
            .min(total_lines.saturating_sub(1));
        let end_line = raw_end
            .div_ceil(HIGHLIGHT_CHUNK_LINES)
            .saturating_mul(HIGHLIGHT_CHUNK_LINES)
            .min(total_lines)
            .max(start_line + 1)
            .min(total_lines);
        let start_byte = self.line_starts.get(start_line).copied().unwrap_or(src_len);
        let end_byte = if end_line >= total_lines {
            src_len
        } else {
            self.line_starts.get(end_line).copied().unwrap_or(src_len)
        };
        let init_state = self
            .chunk_states
            .get(start_line / HIGHLIGHT_CHUNK_LINES)
            .copied()
            .unwrap_or(MultilineState::Normal);
        HighlightWindow {
            start_line,
            end_line,
            start_byte,
            end_byte,
            init_state,
        }
    }
}

/// Fine-grained Luau syntax highlighting tokenizer emitting all 16 [`Tok`] kinds
/// (including `BoolNil`, `TypeKeyword`, `FunctionCall`, `MethodCall`, `Property`,
/// `SelfVar`, `StringEscape`, `Bracket`, and `TypeAnnotation`).
fn tokenize_highlight(src: &str) -> Vec<(std::ops::Range<usize>, Tok)> {
    tokenize_highlight_window(src, 0, src.len(), MultilineState::Normal)
}

/// Tokenizes `src[win_start..win_end]` starting in `init_state`, emitting byte
/// ranges in `src` coordinates. Individual lines longer than
/// `MAX_HIGHLIGHT_LINE_BYTES` are emitted as a single `Tok::Plain` span while
/// preserving multiline `--[=*[` / `[=*[` state transitions across them.
fn tokenize_highlight_window(
    src: &str,
    win_start: usize,
    win_end: usize,
    init_state: MultilineState,
) -> Vec<(std::ops::Range<usize>, Tok)> {
    let win_src = &src[..win_end];
    let b = win_src.as_bytes();
    let mut out = Vec::new();
    let mut i = win_start;
    let mut interp_depths: Vec<usize> = Vec::new();
    // `[[ ... ]]` / `[==[ ... ]==]` long brackets; returns the end index clamped to `win_end`.
    let long_bracket = |at: usize| -> Option<usize> {
        let (level, content_start) = long_bracket_open(b, at)?;
        Some(find_long_close(win_src, content_start, win_end, level).unwrap_or(win_end))
    };
    let next_non_ws = |mut at: usize| -> Option<u8> {
        while at < win_end && (b[at] == b' ' || b[at] == b'\t') {
            at += 1;
        }
        b.get(at).copied()
    };
    let prev_non_ws_pos = |mut at: usize| -> Option<usize> {
        while at > 0 && (b[at - 1] == b' ' || b[at - 1] == b'\t') {
            at -= 1;
        }
        (at > 0).then(|| at - 1)
    };

    // Continue any multiline comment or long string that was already open at `win_start`.
    match init_state {
        MultilineState::Normal => {}
        MultilineState::LongComment(level) | MultilineState::LongString(level) => {
            let tok = if matches!(init_state, MultilineState::LongComment(_)) {
                Tok::Comment
            } else {
                Tok::Str
            };
            let end = find_long_close(win_src, i, win_end, level).unwrap_or(win_end);
            if end > i {
                out.push((i..end, tok));
            }
            i = end;
        }
    }

    let mut cur_line_end = i;

    while i < win_end {
        if i >= cur_line_end {
            cur_line_end = win_src[i..win_end]
                .find('\n')
                .map_or(win_end, |p| i + p + 1);
            let line_bytes = if cur_line_end > i && b[cur_line_end - 1] == b'\n' {
                cur_line_end - 1 - i
            } else {
                cur_line_end - i
            };
            if line_bytes > MAX_HIGHLIGHT_LINE_BYTES {
                out.push((i..cur_line_end, Tok::Plain));
                let next_state =
                    advance_multiline_state(&win_src[i..cur_line_end], MultilineState::Normal);
                i = cur_line_end;
                if let MultilineState::LongComment(level) | MultilineState::LongString(level) =
                    next_state
                {
                    let tok = if matches!(next_state, MultilineState::LongComment(_)) {
                        Tok::Comment
                    } else {
                        Tok::Str
                    };
                    let end = find_long_close(win_src, i, win_end, level).unwrap_or(win_end);
                    if end > i {
                        out.push((i..end, tok));
                    }
                    i = end;
                    cur_line_end = i;
                }
                continue;
            }
        }

        let c = b[i];
        let start = i;
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            i = long_bracket(i + 2)
                .unwrap_or_else(|| win_src[i..].find('\n').map(|p| i + p).unwrap_or(win_end));
            out.push((start..i, Tok::Comment));
        } else if c == b'`' {
            i = scan_backtick_highlight(win_src, i + 1, start, &mut out, &mut interp_depths);
        } else if c == b'"' || c == b'\'' {
            let quote = c;
            let mut seg_start = i;
            i += 1;
            while i < b.len() && b[i] != quote && b[i] != b'\n' {
                if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
                    if i > seg_start {
                        out.push((seg_start..i, Tok::Str));
                    }
                    let esc_start = i;
                    let esc_end = match b[i + 1] {
                        b'x' => (i + 4).min(b.len()),
                        b'u' if b.get(i + 2) == Some(&b'{') => win_src[i + 3..]
                            .find('}')
                            .map(|p| (i + 3 + p + 1).min(b.len()))
                            .unwrap_or((i + 2).min(b.len())),
                        d if d.is_ascii_digit() => {
                            let mut k = i + 2;
                            while k < b.len() && k < i + 4 && b[k].is_ascii_digit() {
                                k += 1;
                            }
                            k
                        }
                        _ => (i + 2).min(b.len()),
                    };
                    let esc_end = snap_char_boundary(win_src, esc_end);
                    out.push((esc_start..esc_end, Tok::StringEscape));
                    i = esc_end;
                    seg_start = i;
                } else {
                    i += 1;
                }
            }
            if i < b.len() && b[i] == quote {
                i += 1;
            }
            if i > seg_start {
                out.push((seg_start..i, Tok::Str));
            }
        } else if let Some(end) = (c == b'[').then(|| long_bracket(i)).flatten() {
            i = end;
            out.push((start..i, Tok::Str));
        } else if c.is_ascii_digit()
            || (c == b'.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            out.push((start..i, Tok::Num));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &win_src[start..i];
            let prev_byte = if start > 0 { Some(b[start - 1]) } else { None };
            let after_dot = prev_byte == Some(b'.');
            let after_colon_direct = prev_byte == Some(b':');
            let after_dot_or_colon = after_dot || after_colon_direct;
            let after_at = prev_byte == Some(b'@');
            let next_b = next_non_ws(i);
            let is_call = matches!(next_b, Some(b'('));
            let is_lua_call = matches!(next_b, Some(b'(' | b'{' | b'"' | b'\''));
            let after_type_sep = prev_non_ws_pos(start).is_some_and(|p| {
                (b[p] == b':' && !is_lua_call)
                    || (b[p] == b'>' && p > 0 && b[p - 1] == b'-')
            });

            let t = if after_at {
                Tok::TypeKeyword
            } else if word == "const" && !after_dot_or_colon && is_const_keyword(win_src, &out, i) {
                Tok::Keyword
            } else if KEYWORDS.contains(&word) && !(word == "continue" && after_dot_or_colon) {
                Tok::Keyword
            } else if BOOL_NIL.contains(&word) && !after_dot_or_colon {
                Tok::BoolNil
            } else if TYPE_KEYWORDS.contains(&word) && !after_dot_or_colon && !(word == "type" && is_call) {
                Tok::TypeKeyword
            } else if word == "self" && !after_dot_or_colon {
                Tok::SelfVar
            } else if after_colon_direct && is_lua_call {
                Tok::MethodCall
            } else if after_type_sep && !after_dot {
                Tok::TypeAnnotation
            } else if after_dot {
                if is_call {
                    Tok::FunctionCall
                } else {
                    Tok::Property
                }
            } else if GLOBALS.contains(&word) {
                Tok::Global
            } else if is_call {
                Tok::FunctionCall
            } else {
                Tok::Plain
            };
            out.push((start..i, t));
        } else if c == b'{' {
            if let Some(d) = interp_depths.last_mut() {
                *d += 1;
            }
            i += 1;
            out.push((start..i, Tok::Bracket));
        } else if c == b'}' {
            i += 1;
            out.push((start..i, Tok::Bracket));
            if let Some(d) = interp_depths.last_mut() {
                if *d > 0 {
                    *d -= 1;
                } else {
                    interp_depths.pop();
                    i = scan_backtick_highlight(win_src, i, i, &mut out, &mut interp_depths);
                }
            }
        } else if matches!(c, b'(' | b')' | b'[' | b']') {
            i += 1;
            out.push((start..i, Tok::Bracket));
        } else if c.is_ascii_punctuation() {
            i += 1;
            out.push((start..i, Tok::Op));
        } else if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            // Coalesce contiguous whitespace within the current line into a single token.
            i += 1;
            while i < cur_line_end && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            out.push((start..i, Tok::Plain));
        } else {
            // Non-ASCII UTF-8 and control characters.
            i += 1;
            while i < b.len() && !win_src.is_char_boundary(i) {
                i += 1;
            }
            out.push((start..i, Tok::Plain));
        }
    }
    out
}

/// Byte start offsets of each 1-based line in `src`.
fn line_starts(src: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            starts.push(i + 1);
        }
    }
    starts
}

/// Byte range of a 1-based line (excluding trailing `\n` / `\r`).
fn line_range_from(src: &str, starts: &[usize], line: usize) -> Option<std::ops::Range<usize>> {
    let idx = line.checked_sub(1)?;
    let start = *starts.get(idx)?;
    let mut end = starts
        .get(idx + 1)
        .map_or(src.len(), |next| next.saturating_sub(1));
    if end > start && src.as_bytes()[end - 1] == b'\r' {
        end -= 1;
    }
    Some(start..end)
}

/// Clamp a byte index inside `src` to a valid UTF-8 char boundary.
fn snap_char_boundary(src: &str, mut pos: usize) -> usize {
    pos = pos.min(src.len());
    while pos > 0 && !src.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Resolve a `ScriptDiag` to a highlighted byte span in `src`.
fn diag_span(src: &str, starts: &[usize], d: &runtime::ScriptDiag) -> Option<std::ops::Range<usize>> {
    let lr = line_range_from(src, starts, d.line)?;
    let begin = snap_char_boundary(src, (lr.start + d.col.saturating_sub(1)).min(lr.end));
    let end = if d.end_line == d.line && d.end_col > d.col {
        snap_char_boundary(src, (lr.start + d.end_col.saturating_sub(1)).min(lr.end))
    } else if d.end_line > d.line {
        line_range_from(src, starts, d.end_line)
            .map(|er| snap_char_boundary(src, (er.start + d.end_col.saturating_sub(1)).min(er.end)))
            .unwrap_or(lr.end)
    } else {
        begin
    };
    if end > begin {
        return Some(begin..end);
    }
    // Zero-width span (e.g. "expected X at end of line"): underline the line's
    // non-whitespace code range rather than leading indentation.
    let line_str = &src[lr.clone()];
    let lead = line_str.len() - line_str.trim_start_matches([' ', '\t']).len();
    let trail = line_str.len() - line_str.trim_end_matches([' ', '\t']).len();
    let a = lr.start + lead;
    let z = lr.end.saturating_sub(trail);
    if z > a {
        Some(a..z)
    } else if lr.end > lr.start {
        Some(lr)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
struct ResolvedTokenStyle {
    color: Color32,
    italic: bool,
    bold: bool,
    underline: bool,
}

impl ResolvedTokenStyle {
    fn from_addon(s: rustudio_addons::TokenStyle) -> Self {
        Self {
            color: crate::addons::rgba_to_color32(s.color),
            italic: s.italic,
            bold: s.bold,
            underline: s.underline,
        }
    }

    const fn plain(color: Color32) -> Self {
        Self {
            color,
            italic: false,
            bold: false,
            underline: false,
        }
    }

    const fn italic(color: Color32) -> Self {
        Self {
            color,
            italic: true,
            bold: false,
            underline: false,
        }
    }
}

/// Active resolved Script Editor theme (either from a selected Script Theme addon
/// or falling back to Roblox Studio Settings `script_colors()` with zero regression).
#[derive(Debug, Clone, Copy)]
pub struct ResolvedScriptTheme {
    plain: ResolvedTokenStyle,
    keyword: ResolvedTokenStyle,
    bool_nil: ResolvedTokenStyle,
    type_keyword: ResolvedTokenStyle,
    global: ResolvedTokenStyle,
    function_call: ResolvedTokenStyle,
    method_call: ResolvedTokenStyle,
    property: ResolvedTokenStyle,
    self_var: ResolvedTokenStyle,
    string: ResolvedTokenStyle,
    string_escape: ResolvedTokenStyle,
    number: ResolvedTokenStyle,
    comment: ResolvedTokenStyle,
    operator: ResolvedTokenStyle,
    bracket: ResolvedTokenStyle,
    type_annotation: ResolvedTokenStyle,
    pub background: Color32,
    pub gutter_bg: Color32,
    pub gutter_fg: Color32,
    pub gutter_active_fg: Color32,
    pub bracket_match_bg: Color32,
    pub search_match_bg: Color32,
    pub search_active_bg: Color32,
    pub diag_error_bg: Color32,
    pub diag_warn_bg: Color32,
    pub decor: decor::DecorColors,
}

impl ResolvedScriptTheme {
    /// Resolves the active theme: selected addon `ScriptTheme`, else `studio_settings::script_colors()`.
    pub fn active() -> Self {
        if let Some(st) = crate::addons::active_script_theme() {
            Self::from_addon(&st)
        } else {
            Self::from_studio_settings(&crate::studio_settings::script_colors())
        }
    }

    pub fn from_addon(st: &rustudio_addons::ScriptTheme) -> Self {
        let c = crate::addons::rgba_to_color32;
        let t = &st.tokens;
        let ch = &st.chrome;
        Self {
            plain: ResolvedTokenStyle::from_addon(t.plain),
            keyword: ResolvedTokenStyle::from_addon(t.keyword),
            bool_nil: ResolvedTokenStyle::from_addon(t.bool_nil),
            type_keyword: ResolvedTokenStyle::from_addon(t.type_keyword),
            global: ResolvedTokenStyle::from_addon(t.global),
            function_call: ResolvedTokenStyle::from_addon(t.function_call),
            method_call: ResolvedTokenStyle::from_addon(t.method_call),
            property: ResolvedTokenStyle::from_addon(t.property),
            self_var: ResolvedTokenStyle::from_addon(t.self_var),
            string: ResolvedTokenStyle::from_addon(t.string),
            string_escape: ResolvedTokenStyle::from_addon(t.string_escape),
            number: ResolvedTokenStyle::from_addon(t.number),
            comment: ResolvedTokenStyle::from_addon(t.comment),
            operator: ResolvedTokenStyle::from_addon(t.operator),
            bracket: ResolvedTokenStyle::from_addon(t.bracket),
            type_annotation: ResolvedTokenStyle::from_addon(t.type_annotation),
            background: c(ch.background),
            gutter_bg: c(ch.gutter_bg),
            gutter_fg: c(ch.gutter_fg),
            gutter_active_fg: c(ch.gutter_active_fg),
            bracket_match_bg: c(ch.bracket_match_bg),
            search_match_bg: c(ch.search_match_bg),
            search_active_bg: c(ch.search_active_bg),
            diag_error_bg: c(ch.diag_error_bg),
            diag_warn_bg: c(ch.diag_warn_bg),
            decor: decor::DecorColors {
                gutter_bg: c(ch.gutter_bg),
                active_line_bg: c(ch.active_line_bg),
                indent_guide: c(ch.indent_guide),
                indent_guide_active: c(ch.indent_guide_active),
                diff_added: c(ch.diff_added),
                diff_modified: c(ch.diff_modified),
                diff_removed: c(ch.diff_removed),
                overview_thumb: c(ch.overview_thumb),
                overview_caret: c(ch.overview_caret),
            },
        }
    }

    pub fn from_studio_settings(sc: &crate::studio_settings::ScriptColors) -> Self {
        Self {
            plain: ResolvedTokenStyle::plain(sc.text),
            keyword: ResolvedTokenStyle::plain(sc.keyword),
            bool_nil: ResolvedTokenStyle::plain(sc.keyword),
            type_keyword: ResolvedTokenStyle::plain(sc.keyword),
            global: ResolvedTokenStyle::plain(sc.builtin),
            function_call: ResolvedTokenStyle::plain(sc.text),
            method_call: ResolvedTokenStyle::plain(sc.text),
            property: ResolvedTokenStyle::plain(sc.text),
            self_var: ResolvedTokenStyle::plain(sc.builtin),
            string: ResolvedTokenStyle::plain(sc.string),
            string_escape: ResolvedTokenStyle::plain(sc.string),
            number: ResolvedTokenStyle::plain(sc.number),
            comment: ResolvedTokenStyle::italic(sc.comment),
            operator: ResolvedTokenStyle::plain(sc.operator),
            bracket: ResolvedTokenStyle::plain(sc.operator),
            type_annotation: ResolvedTokenStyle::plain(sc.text),
            background: sc.background,
            gutter_bg: theme::panel_dark(),
            gutter_fg: theme::text_dim(),
            gutter_active_fg: theme::text(),
            bracket_match_bg: Color32::from_rgba_unmultiplied(110, 175, 255, 58),
            search_match_bg: Color32::from_rgba_unmultiplied(90, 165, 255, 48),
            search_active_bg: Color32::from_rgba_unmultiplied(245, 185, 65, 95),
            diag_error_bg: Color32::from_rgba_unmultiplied(240, 96, 86, 26),
            diag_warn_bg: Color32::from_rgba_unmultiplied(240, 190, 70, 20),
            decor: decor::DecorColors::default(),
        }
    }

    fn style_for(&self, tok: Tok) -> ResolvedTokenStyle {
        match tok {
            Tok::Plain => self.plain,
            Tok::Keyword => self.keyword,
            Tok::BoolNil => self.bool_nil,
            Tok::TypeKeyword => self.type_keyword,
            Tok::Global => self.global,
            Tok::FunctionCall => self.function_call,
            Tok::MethodCall => self.method_call,
            Tok::Property => self.property,
            Tok::SelfVar => self.self_var,
            Tok::Str => self.string,
            Tok::StringEscape => self.string_escape,
            Tok::Num => self.number,
            Tok::Comment => self.comment,
            Tok::Op => self.operator,
            Tok::Bracket => self.bracket,
            Tok::TypeAnnotation => self.type_annotation,
        }
    }
}

/// Highlights Luau source using an explicit [`ResolvedScriptTheme`] (used by the
/// editor and by the live syntax preview inside `Manage Addons > Appearance`).
pub fn highlight_with_theme(
    src: &str,
    diags: &[runtime::ScriptDiag],
    bracket_pair: Option<&(std::ops::Range<usize>, std::ops::Range<usize>)>,
    search_matches: &[std::ops::Range<usize>],
    active_match: Option<usize>,
    font: FontId,
    st: &ResolvedScriptTheme,
) -> LayoutJob {
    highlight_with_theme_and_swatches(
        src,
        diags,
        bracket_pair,
        search_matches,
        active_match,
        &[],
        0.0,
        font,
        st,
    )
}

/// Scripts larger than this use viewport-windowed syntax highlighting (plain
/// sections outside the visible chunked window, full syntax highlighting inside
/// it). Individual lines longer than `MAX_HIGHLIGHT_LINE_BYTES` (e.g. minified
/// or embedded data lines) are emitted as plain text without disabling syntax
/// highlighting for the rest of the file.
const LARGE_SCRIPT_HIGHLIGHT_BYTES: usize = 64 * 1024;
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4 * 1024;

/// Fast O(1) pre-check before calling `decor::matching_pair`: returns `true`
/// only when the byte before or at `cursor_byte` belongs to a bracket (`()[]{}`)
/// or a Luau block-matching keyword (`function`/`then`/`do`/`repeat`/`end`/`until`).
fn cursor_could_match_pair(src: &str, cursor_byte: usize) -> bool {
    let b = src.as_bytes();
    let check_at = |pos: usize| -> bool {
        let Some(&ch) = b.get(pos) else {
            return false;
        };
        if matches!(ch, b'(' | b')' | b'{' | b'}' | b'[' | b']') {
            return true;
        }
        if ch.is_ascii_alphanumeric() || ch == b'_' {
            let mut s = pos;
            while s > 0 && (b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'_') {
                s -= 1;
            }
            let mut e = pos + 1;
            while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'_') {
                e += 1;
            }
            return matches!(
                &src[s..e],
                "function" | "then" | "do" | "repeat" | "end" | "until"
            );
        }
        false
    };
    (cursor_byte > 0 && check_at(cursor_byte - 1)) || check_at(cursor_byte)
}

fn hash_str_u64(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Builds the line-number gutter galley while coalescing consecutive lines of
/// identical color into a single `LayoutSection` instead of one section per line.
fn build_gutter_galley(
    ui: &egui::Ui,
    lines: usize,
    digits: usize,
    caret_line: Option<usize>,
    line_sev: &HashMap<usize, runtime::DiagSeverity>,
    font: &FontId,
    script_theme: &ResolvedScriptTheme,
) -> Arc<egui::Galley> {
    let mut gutter = LayoutJob::default();
    let mut run = String::new();
    let mut run_color: Option<Color32> = None;
    let err_col = theme::error();
    let warn_col = theme::warn();
    for n in 1..=lines {
        let c = match line_sev.get(&n) {
            Some(runtime::DiagSeverity::Error) => err_col,
            Some(runtime::DiagSeverity::Warning) => warn_col,
            None if caret_line == Some(n) => script_theme.gutter_active_fg,
            None => script_theme.gutter_fg,
        };
        if let Some(prev) = run_color {
            if prev != c {
                gutter.append(
                    &run,
                    0.0,
                    TextFormat {
                        font_id: font.clone(),
                        color: prev,
                        ..Default::default()
                    },
                );
                run.clear();
                run_color = Some(c);
            }
        } else {
            run_color = Some(c);
        }
        use std::fmt::Write;
        let _ = write!(run, "{n:>digits$}");
        if n != lines {
            run.push('\n');
        }
    }
    if let Some(prev) = run_color {
        if !run.is_empty() {
            gutter.append(
                &run,
                0.0,
                TextFormat {
                    font_id: font.clone(),
                    color: prev,
                    ..Default::default()
                },
            );
        }
    }
    ui.fonts_mut(|f| f.layout_job(gutter))
}

#[allow(clippy::too_many_arguments)]
fn highlight_with_theme_and_swatches(
    src: &str,
    diags: &[runtime::ScriptDiag],
    bracket_pair: Option<&(std::ops::Range<usize>, std::ops::Range<usize>)>,
    search_matches: &[std::ops::Range<usize>],
    active_match: Option<usize>,
    swatch_starts: &[usize],
    swatch_slot_w: f32,
    font: FontId,
    st: &ResolvedScriptTheme,
) -> LayoutJob {
    highlight_with_theme_and_swatches_windowed(
        src,
        diags,
        bracket_pair,
        search_matches,
        active_match,
        swatch_starts,
        swatch_slot_w,
        font,
        st,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn highlight_with_theme_and_swatches_windowed(
    src: &str,
    diags: &[runtime::ScriptDiag],
    bracket_pair: Option<&(std::ops::Range<usize>, std::ops::Range<usize>)>,
    search_matches: &[std::ops::Range<usize>],
    active_match: Option<usize>,
    swatch_starts: &[usize],
    swatch_slot_w: f32,
    font: FontId,
    st: &ResolvedScriptTheme,
    window: Option<HighlightWindow>,
    pre_line_starts: Option<&[usize]>,
) -> LayoutJob {
    struct RunCoalescer<'a> {
        src: &'a str,
        job: LayoutJob,
        pending: Option<(usize, usize, f32, TextFormat)>,
    }
    impl<'a> RunCoalescer<'a> {
        fn new(src: &'a str) -> Self {
            let mut job = LayoutJob::default();
            job.text.reserve(src.len());
            Self {
                src,
                job,
                pending: None,
            }
        }
        fn push(&mut self, start: usize, end: usize, leading_space: f32, fmt: TextFormat) {
            if start >= end {
                return;
            }
            if leading_space == 0.0 {
                if let Some((_, ref mut p_end, _, ref p_fmt)) = self.pending {
                    if *p_end == start && *p_fmt == fmt {
                        *p_end = end;
                        return;
                    }
                }
            }
            self.flush();
            self.pending = Some((start, end, leading_space, fmt));
        }
        fn flush(&mut self) {
            if let Some((s, e, ls, fmt)) = self.pending.take() {
                self.job.append(&self.src[s..e], ls, fmt);
            }
        }
        fn finish(mut self) -> LayoutJob {
            self.flush();
            self.job
        }
    }

    let plain_style = st.style_for(Tok::Plain);
    let plain_fmt = TextFormat {
        font_id: font.clone(),
        color: plain_style.color,
        italics: plain_style.italic,
        underline: if plain_style.underline {
            Stroke::new(1.0, plain_style.color)
        } else {
            Stroke::NONE
        },
        background: Color32::TRANSPARENT,
        ..Default::default()
    };

    let eff_window = if let Some(w) = window {
        HighlightWindow {
            start_byte: w.start_byte.min(src.len()),
            end_byte: w.end_byte.min(src.len()),
            ..w
        }
    } else if src.len() > LARGE_SCRIPT_HIGHLIGHT_BYTES {
        // Default top-of-file viewport window when caller does not supply scroll info.
        let max_lines = HIGHLIGHT_CHUNK_LINES * 4;
        let mut end_byte = src.len();
        let mut lines_seen = 0usize;
        for (idx, &byte) in src.as_bytes().iter().enumerate() {
            if byte == b'\n' {
                lines_seen += 1;
                if lines_seen >= max_lines {
                    end_byte = idx + 1;
                    break;
                }
            }
        }
        HighlightWindow {
            start_line: 0,
            end_line: lines_seen.max(1),
            start_byte: 0,
            end_byte,
            init_state: MultilineState::Normal,
        }
    } else {
        HighlightWindow {
            start_line: 0,
            end_line: usize::MAX,
            start_byte: 0,
            end_byte: src.len(),
            init_state: MultilineState::Normal,
        }
    };

    let win_start = eff_window.start_byte;
    let win_end = eff_window.end_byte.max(win_start);
    let mut coalescer = RunCoalescer::new(src);

    if win_start > 0 {
        coalescer.push(0, win_start, 0.0, plain_fmt.clone());
    }

    let spans: Vec<(std::ops::Range<usize>, runtime::DiagSeverity)> = if diags.is_empty() {
        Vec::new()
    } else {
        let starts_owned;
        let starts: &[usize] = if let Some(ls) = pre_line_starts {
            ls
        } else {
            starts_owned = line_starts(src);
            &starts_owned
        };
        diags
            .iter()
            .filter_map(|d| diag_span(src, starts, d).map(|r| (r, d.severity)))
            .filter(|(r, _)| r.end > win_start && r.start < win_end)
            .collect()
    };
    let win_bracket = bracket_pair.filter(|(b1, b2)| {
        (b1.end > win_start && b1.start < win_end) || (b2.end > win_start && b2.start < win_end)
    });
    let win_matches: Vec<(usize, std::ops::Range<usize>)> = search_matches
        .iter()
        .enumerate()
        .filter(|(_, m)| m.end > win_start && m.start < win_end)
        .map(|(mi, m)| (mi, m.clone()))
        .collect();
    let bold_font = FontId::new(font.size, egui::FontFamily::Name("mono-bold".into()));
    let has_overlays = !spans.is_empty() || win_bracket.is_some() || !win_matches.is_empty();

    for (range, tok) in tokenize_highlight_window(src, win_start, win_end, eff_window.init_state) {
        let style = st.style_for(tok);
        if !has_overlays {
            if range.start == range.end {
                continue;
            }
            let underline = if style.underline {
                Stroke::new(1.0, style.color)
            } else {
                Stroke::NONE
            };
            let fmt = TextFormat {
                font_id: if style.bold { bold_font.clone() } else { font.clone() },
                color: style.color,
                italics: style.italic,
                underline,
                background: Color32::TRANSPARENT,
                ..Default::default()
            };
            let leading_space =
                if swatch_slot_w > 0.0 && swatch_starts.binary_search(&range.start).is_ok() {
                    swatch_slot_w
                } else {
                    0.0
                };
            coalescer.push(range.start, range.end, leading_space, fmt);
            continue;
        }
        let mut cuts = vec![range.start, range.end];
        for (e, _) in &spans {
            if e.end <= range.start || e.start >= range.end {
                continue;
            }
            for p in [e.start, e.end] {
                if p > range.start && p < range.end {
                    cuts.push(p);
                }
            }
        }
        if let Some((b1, b2)) = win_bracket {
            for b in [b1, b2] {
                for p in [b.start, b.end] {
                    if p > range.start && p < range.end {
                        cuts.push(p);
                    }
                }
            }
        }
        for (_, m) in &win_matches {
            if m.end <= range.start || m.start >= range.end {
                continue;
            }
            for p in [m.start, m.end] {
                if p > range.start && p < range.end {
                    cuts.push(p);
                }
            }
        }
        cuts.sort_unstable();
        cuts.dedup();
        for w in cuts.windows(2) {
            let (a, z) = (w[0], w[1]);
            if a == z {
                continue;
            }
            let mut sev: Option<runtime::DiagSeverity> = None;
            for (e, s) in &spans {
                if a >= e.start && z <= e.end && e.start != e.end {
                    sev = match (sev, *s) {
                        (Some(runtime::DiagSeverity::Error), _)
                        | (_, runtime::DiagSeverity::Error) => {
                            Some(runtime::DiagSeverity::Error)
                        }
                        _ => Some(runtime::DiagSeverity::Warning),
                    };
                }
            }
            let in_bracket = win_bracket.is_some_and(|(b1, b2)| {
                (a >= b1.start && z <= b1.end) || (a >= b2.start && z <= b2.end)
            });
            let mut match_kind: u8 = 0; // 1 = other match, 2 = active match
            for (mi, m) in &win_matches {
                if a >= m.start && z <= m.end && m.start != m.end {
                    match_kind = if active_match == Some(*mi) {
                        2
                    } else {
                        match_kind.max(1)
                    };
                }
            }

            let underline = match sev {
                Some(runtime::DiagSeverity::Error) => Stroke::new(1.5, theme::error()),
                Some(runtime::DiagSeverity::Warning) => Stroke::new(1.5, theme::warn()),
                None if style.underline => Stroke::new(1.0, style.color),
                None => Stroke::NONE,
            };
            let background = if match_kind == 2 {
                st.search_active_bg
            } else if match_kind == 1 {
                st.search_match_bg
            } else if in_bracket {
                st.bracket_match_bg
            } else {
                match sev {
                    Some(runtime::DiagSeverity::Error) => st.diag_error_bg,
                    Some(runtime::DiagSeverity::Warning) => st.diag_warn_bg,
                    None => Color32::TRANSPARENT,
                }
            };
            let fmt = TextFormat {
                font_id: if style.bold { bold_font.clone() } else { font.clone() },
                color: style.color,
                italics: style.italic,
                underline,
                background,
                ..Default::default()
            };
            let leading_space = if swatch_slot_w > 0.0 && swatch_starts.binary_search(&a).is_ok() {
                swatch_slot_w
            } else {
                0.0
            };
            coalescer.push(a, z, leading_space, fmt);
        }
    }

    if win_end < src.len() {
        coalescer.push(win_end, src.len(), 0.0, plain_fmt);
    }

    coalescer.finish()
}

/// A highlighted layout job with diagnostics, matching bracket/block highlights,
/// and Find match highlights.
pub fn highlight_with_overlays(
    src: &str,
    diags: &[runtime::ScriptDiag],
    bracket_pair: Option<&(std::ops::Range<usize>, std::ops::Range<usize>)>,
    search_matches: &[std::ops::Range<usize>],
    active_match: Option<usize>,
    font: FontId,
) -> LayoutJob {
    let st = ResolvedScriptTheme::active();
    highlight_with_theme(src, diags, bracket_pair, search_matches, active_match, font, &st)
}

/// A highlighted layout job; error and warning spans get underlines and tints.
pub fn highlight_with_diags(
    src: &str,
    diags: &[runtime::ScriptDiag],
    font: FontId,
) -> LayoutJob {
    highlight_with_overlays(src, diags, None, &[], None, font)
}

/// A highlighted layout job; the error line gets a red wavy-looking underline.
pub fn highlight(src: &str, error_line: Option<usize>, font: FontId) -> LayoutJob {
    let one: Vec<runtime::ScriptDiag> = error_line
        .into_iter()
        .map(|line| runtime::ScriptDiag {
            severity: runtime::DiagSeverity::Error,
            line,
            col: 1,
            end_line: line,
            end_col: 1,
            message: String::new(),
        })
        .collect();
    highlight_with_diags(src, &one, font)
}

pub struct ScriptBuf {
    pub text: String,
    pub analysis: analysis::AnalysisResult,
    pub show_diags: bool,
    checked: Option<String>,
    checked_dom_rev: u64,
    edited: Instant,
    /// Plugins' ScriptEditorService analysis results (line, message) and
    /// autocomplete items (label, text) for the text they were made for.
    plugin_diags: Vec<(i64, String)>,
    plugin_checked: Option<String>,
    /// Phase 2B programmable addon diagnostics & line decorations (`rustudio.editor.on_change`).
    addon_diags: Vec<crate::addons::host::AddonScriptDiag>,
    addon_decorations: Vec<crate::addons::host::AddonLineDecoration>,
    addon_checked: Option<(String, u64)>,
    completions: Vec<(String, String)>,
    autocomplete: autocomplete::State,
    pub code_assist: code_assist::BufferState,
    active_snippet: Option<snippets::SnippetSession>,
    pub find: edit_ops::FindState,
    pub goto_line: edit_ops::GotoLineState,
    fn_spans: Vec<decor::FnSpan>,
    fn_spans_for: Option<String>,
    color_swatches: Vec<color_swatches::ColorSwatch>,
    color_swatches_for: Option<String>,
    color_picker: Option<color_swatches::ColorPickerPopup>,
    diff_lines: HashMap<usize, decor::LineDiff>,
    diff_sig: Option<(usize, usize)>,
    pub(crate) last_cursor: (usize, usize),
    last_scroll_y: f32,
    last_content_size: egui::Vec2,
    last_code_height: f32,
    pending_scroll_y: Option<f32>,
    touch_select_scroll: TouchSelectScrollState,
    cached_galley: Option<(u64, Arc<egui::Galley>)>,
    cached_gutter: Option<(u64, Arc<egui::Galley>)>,
    /// Cached line-start offsets & 64-line chunk multiline lexical states for large scripts.
    multiline_index: Option<MultilineIndex>,
    /// Cached bracket/block match pair keyed by `(text_len, text_hash, cursor_byte)`.
    cached_bracket_pair: Option<(
        usize,
        u64,
        Option<usize>,
        Option<(std::ops::Range<usize>, std::ops::Range<usize>)>,
    )>,
    /// Cached signature help keyed by `(text_len, text_hash, cursor_byte, symbols_len)`.
    cached_sig_help: Option<(usize, u64, usize, usize, Option<analysis::SignatureHelp>)>,
    /// Active touch long-press state `(started_at, press_origin, fired)` for word selection.
    touch_long_press: Option<(Instant, egui::Pos2, bool)>,
    /// Word range selected by a touch long-press, preserved across finger lift so
    /// `TextEdit`'s `clicked()` handler does not collapse it back to a caret.
    touch_long_press_range: Option<egui::text::CCursorRange>,
    /// Last frame's bounding rect of the floating touch clipboard pill (for focus retention).
    touch_clipboard_rect: Option<egui::Rect>,
    /// Last frame's bounding rect of the top-right overlay pill (for focus retention).
    top_right_pill_rect: Option<egui::Rect>,
}

#[derive(Default)]
pub struct ScriptTabs {
    pub bufs: HashMap<Ref, ScriptBuf>,
    pub code_assist: code_assist::CodeAssistManager,
    /// Lines (1-based) to put the cursor on and scroll to once the tab
    /// draws (the profiler's "Open script at line N").
    pub goto: HashMap<Ref, usize>,
    pub global_find: edit_ops::GlobalFindState,
    pub close_requested: Option<Ref>,
    pub next_tab_requested: bool,
    pub split_requested: Option<Ref>,
    /// Script editor that most recently held focus (used by `Edit` menu Cut/Copy/Paste/Select All
    /// since opening the menu bar steals egui focus from the `TextEdit`).
    pub last_focused: Option<Ref>,
    /// Most recently rendered `(script_ref, cumulative_frame_nr)`.
    pub last_drawn: Option<(Ref, u64)>,
}

/// Reads plain-text clipboard contents across Wayland, Android, iOS, Web, and
/// in-app clipboard fallbacks.
pub(crate) fn read_text_clipboard() -> Option<String> {
    crate::wayland_dnd::read_selection_text().or_else(crate::android_bridge::clipboard_get)
}

/// Non-prompting check used to enable/disable Paste UI items without triggering
/// `window.prompt` on `wasm32` during passive menu/HUD rendering.
pub(crate) fn can_paste_text_clipboard() -> bool {
    crate::wayland_dnd::read_selection_text().is_some() || crate::android_bridge::has_clipboard_text()
}

/// Returns the character-index `CCursorRange` covering the word/token at `char_idx`,
/// matching `egui`'s word selection rules (`alphanumeric | '_'`).
pub(crate) fn word_char_range_at(text: &str, char_idx: usize) -> egui::text::CCursorRange {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return egui::text::CCursorRange::one(egui::text::CCursor::new(0));
    }
    let class = |c: char| -> u8 {
        if c.is_alphanumeric() || c == '_' {
            0
        } else if c == '\n' {
            3
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut at = char_idx.min(chars.len() - 1);
    if class(chars[at]) == 3 && at > 0 && class(chars[at - 1]) != 3 {
        at -= 1;
    }
    let k = class(chars[at]);
    if k >= 2 {
        return egui::text::CCursorRange::two(
            egui::text::CCursor::new(at),
            egui::text::CCursor::new(at + 1),
        );
    }
    let mut a = at;
    while a > 0 && class(chars[a - 1]) == k {
        a -= 1;
    }
    let mut b = at + 1;
    while b < chars.len() && class(chars[b]) == k {
        b += 1;
    }
    egui::text::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b))
}

#[derive(Clone, Copy)]
enum ScriptToolbarAction {
    Undo,
    Redo,
    SelectAll,
    Copy,
    Cut,
    Paste,
    FormatDocument,
}

#[derive(Clone, Copy)]
pub enum ScriptMobileAction<'a> {
    Undo,
    Redo,
    SelectAll,
    Copy,
    Cut,
    Insert(&'a str),
    /// Inserts text and moves the cursor back by `cursor_back` chars (e.g. `1`
    /// for `"()"`, `"{}"`, `"\"\""` so the caret lands inside the pair).
    InsertWithOffset(&'a str, usize),
}

impl Editor {
    pub(crate) fn uses_script_dom(&self) -> bool {
        web_dom::is_enabled() && self.ui.addon_host.allows_dom_editor()
    }

    /// Returns the script that should handle top-level `Edit` menu commands
    /// (`Cut` / `Copy` / `Paste` / `Select All` / `Undo` / `Redo`) when a script
    /// editor is visible on screen and was the last focused surface.
    pub fn active_script_for_edit(&self, ctx: &egui::Context) -> Option<Ref> {
        let frame_nr = ctx.cumulative_frame_nr();
        let (drawn_r, drawn_frame) = self.scripts.last_drawn?;
        if frame_nr.saturating_sub(drawn_frame) > 2 {
            return None;
        }
        self.game.doc.dom.get_by_ref(drawn_r)?;
        if self.uses_script_dom() && web_dom::active_script() == Some(drawn_r) {
            return Some(drawn_r);
        }
        if let Some(focused_id) = ctx.memory(|m| m.focused()) {
            return (focused_id == egui::Id::new(("script_text", drawn_r))).then_some(drawn_r);
        }
        (self.scripts.last_focused == Some(drawn_r)).then_some(drawn_r)
    }

    /// Lightweight check for `action_state` (no `egui::Context` needed).
    pub fn has_active_edit_script(&self) -> bool {
        if self.uses_script_dom() {
            if let Some(r) = web_dom::active_script() {
                if self.scripts.last_drawn.is_some_and(|(dr, _)| dr == r)
                    && self.game.doc.dom.get_by_ref(r).is_some()
                {
                    return true;
                }
            }
        }
        let Some(r) = self.scripts.last_focused else {
            return false;
        };
        self.scripts.last_drawn.is_some_and(|(dr, _)| dr == r)
            && self.game.doc.dom.get_by_ref(r).is_some()
    }

    /// Executes a clipboard / selection / local-undo action on script `r`.
    /// Returns `true` if handled on the script editor.
    pub fn exec_script_edit_action(&mut self, ctx: &egui::Context, r: Ref, action: &str) -> bool {
        let touch = rustudio_core::rustudio_settings::touch_device()
            || rustudio_core::rustudio_settings::mobile_ui();
        match action {
            "copy" => {
                if let Some(txt) = self.script_mobile_action(ctx, r, ScriptMobileAction::Copy) {
                    if touch {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                    }
                    crate::android_bridge::clipboard_set(&txt);
                    ctx.copy_text(txt);
                }
                true
            }
            "cut" => {
                if let Some(txt) = self.script_mobile_action(ctx, r, ScriptMobileAction::Cut) {
                    if touch {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                    }
                    crate::android_bridge::clipboard_set(&txt);
                    ctx.copy_text(txt);
                }
                true
            }
            "paste" => {
                if let Some(clip) = read_text_clipboard() {
                    if !clip.is_empty() {
                        if touch {
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                        }
                        self.script_mobile_action(ctx, r, ScriptMobileAction::Insert(&clip));
                    }
                }
                true
            }
            "select_all" => {
                if touch {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                }
                self.script_mobile_action(ctx, r, ScriptMobileAction::SelectAll);
                true
            }
            "undo" => {
                if self.script_undo_redo_state(ctx, r).0 {
                    self.script_mobile_action(ctx, r, ScriptMobileAction::Undo);
                    true
                } else {
                    false
                }
            }
            "redo" => {
                if self.script_undo_redo_state(ctx, r).1 {
                    self.script_mobile_action(ctx, r, ScriptMobileAction::Redo);
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Returns `(can_undo, can_redo)` for the given script's local text undo stack
    /// (completely isolated from the global scene/document undo stack).
    pub fn script_undo_redo_state(&self, ctx: &egui::Context, r: Ref) -> (bool, bool) {
        if self.uses_script_dom() && web_dom::active_script() == Some(r) {
            return (true, true);
        }
        let Some(buf) = self.scripts.bufs.get(&r) else {
            return (false, false);
        };
        let editor_id = egui::Id::new(("script_text", r));
        let Some(st) = egui::TextEdit::load_state(ctx, editor_id) else {
            return (false, false);
        };
        let len = buf.text.chars().count();
        let cur_range = st
            .cursor
            .char_range()
            .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(len)));
        let current = (cur_range, buf.text.clone());
        let undoer = st.undoer();
        (undoer.has_undo(&current), undoer.has_redo(&current))
    }

    /// Returns `true` if `r`'s script `TextEdit` currently holds a non-empty selection range.
    pub fn script_has_selection(&self, ctx: &egui::Context, r: Ref) -> bool {
        let editor_id = egui::Id::new(("script_text", r));
        egui::TextEdit::load_state(ctx, editor_id)
            .and_then(|st| st.cursor.char_range())
            .is_some_and(|cr| cr.primary.index.0 != cr.secondary.index.0)
    }

    /// Touch-friendly Undo / Redo / Select All / Copy / Cut / Paste / snippet insert
    /// that operates strictly on the active script's `TextEditState` without touching
    /// the global scene undo stack or dropping cursor focus.
    pub fn script_mobile_action(
        &mut self,
        ctx: &egui::Context,
        r: Ref,
        action: ScriptMobileAction<'_>,
    ) -> Option<String> {
        let source = match self.game.doc.prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        let editor_id = egui::Id::new(("script_text", r));
        let web_dom_active = self.uses_script_dom() && web_dom::active_script() == Some(r);
        let buf = self.scripts.bufs.entry(r).or_insert_with(|| ScriptBuf {
            text: source.clone(),
            analysis: analysis::AnalysisResult::default(),
            show_diags: false,
            checked: None,
            checked_dom_rev: u64::MAX,
            edited: Instant::now(),
            plugin_diags: Vec::new(),
            plugin_checked: None,
            addon_diags: Vec::new(),
            addon_decorations: Vec::new(),
            addon_checked: None,
            completions: Vec::new(),
            autocomplete: autocomplete::State::default(),
            code_assist: code_assist::BufferState::default(),
            active_snippet: None,
            find: edit_ops::FindState::default(),
            goto_line: edit_ops::GotoLineState::default(),
            fn_spans: Vec::new(),
            fn_spans_for: None,
            color_swatches: Vec::new(),
            color_swatches_for: None,
            color_picker: None,
            diff_lines: HashMap::new(),
            diff_sig: None,
            last_cursor: (1, 1),
            last_scroll_y: 0.0,
            last_content_size: egui::Vec2::ZERO,
            last_code_height: 0.0,
            pending_scroll_y: None,
            touch_select_scroll: TouchSelectScrollState::default(),
            cached_galley: None,
            cached_gutter: None,
            multiline_index: None,
            cached_bracket_pair: None,
            cached_sig_help: None,
            touch_long_press: None,
            touch_long_press_range: None,
            touch_clipboard_rect: None,
            top_right_pill_rect: None,
        });
        let chars: Vec<char> = buf.text.chars().collect();
        let len = chars.len();
        let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
        let cur_range = st
            .cursor
            .char_range()
            .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(len)));
        let (lo, hi) = {
            let a = cur_range.primary.index.0.min(len);
            let b = cur_range.secondary.index.0.min(len);
            (a.min(b), a.max(b))
        };

        let dom_script_id = format!("{r:?}");
        if web_dom_active {
            match action {
                ScriptMobileAction::Undo => {
                    web_dom::exec_command("undo", None);
                    return None;
                }
                ScriptMobileAction::Redo => {
                    web_dom::exec_command("redo", None);
                    return None;
                }
                ScriptMobileAction::SelectAll => {
                    web_dom::exec_command("select_all", None);
                    return None;
                }
                ScriptMobileAction::Insert(ins) if !ins.is_empty() => {
                    web_dom::exec_command("insert", Some(ins));
                    return None;
                }
                _ => {}
            }
        }

        match action {
            ScriptMobileAction::Undo | ScriptMobileAction::Redo => {
                let before = buf.text.clone();
                let current = (cur_range, before.clone());
                let mut undoer = st.undoer();
                let next_state = if matches!(action, ScriptMobileAction::Undo) {
                    undoer.undo(&current).cloned()
                } else {
                    undoer.redo(&current).cloned()
                };
                if let Some((next_range, next_text)) = next_state {
                    if next_text != before {
                        buf.text = next_text.clone();
                        buf.edited = Instant::now();
                        buf.checked = None;
                        buf.autocomplete.dismiss();
                        buf.code_assist.clear_all();
                        st.cursor.set_char_range(Some(next_range));
                        st.set_undoer(undoer);
                        st.store(ctx, editor_id);
                        ctx.memory_mut(|m| m.request_focus(editor_id));
                        if let Some(c) = crate::plugin_host::script_docs::diff(&before, &next_text) {
                            crate::plugin_host::script_docs::changed(r, vec![c]);
                        }
                        self.game.doc.set_props(
                            "Edit script",
                            vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(next_text))],
                            Some(format!("source:{r:?}")),
                        );
                    } else {
                        ctx.memory_mut(|m| m.request_focus(editor_id));
                    }
                } else {
                    ctx.memory_mut(|m| m.request_focus(editor_id));
                }
                None
            }
            ScriptMobileAction::SelectAll => {
                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(len),
                )));
                st.store(ctx, editor_id);
                ctx.memory_mut(|m| m.request_focus(editor_id));
                None
            }
            ScriptMobileAction::Copy => {
                let copied: String = if lo < hi {
                    chars[lo..hi].iter().collect()
                } else {
                    buf.text.clone()
                };
                ctx.memory_mut(|m| m.request_focus(editor_id));
                (!copied.is_empty()).then_some(copied)
            }
            ScriptMobileAction::Cut => {
                let (cut_lo, cut_hi) = if lo < hi { (lo, hi) } else { (0, len) };
                if cut_lo == cut_hi {
                    ctx.memory_mut(|m| m.request_focus(editor_id));
                    return None;
                }
                let before = buf.text.clone();
                let mut undoer = st.undoer();
                undoer.add_undo(&(cur_range, before.clone()));
                let copied: String = chars[cut_lo..cut_hi].iter().collect();
                let mut next: String = chars[..cut_lo].iter().collect();
                next.extend(&chars[cut_hi..]);
                let next_range = egui::text::CCursorRange::one(egui::text::CCursor::new(cut_lo));
                undoer.add_undo(&(next_range, next.clone()));
                buf.text = next.clone();
                buf.edited = Instant::now();
                buf.checked = None;
                st.cursor.set_char_range(Some(next_range));
                st.set_undoer(undoer);
                st.store(ctx, editor_id);
                ctx.memory_mut(|m| m.request_focus(editor_id));
                if let Some(c) = crate::plugin_host::script_docs::diff(&before, &next) {
                    crate::plugin_host::script_docs::changed(r, vec![c]);
                }
                self.game.doc.set_props(
                    "Edit script",
                    vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(next))],
                    Some(format!("source:{r:?}")),
                );
                if web_dom_active {
                    web_dom::mark_external_edit(&dom_script_id, Some((cut_lo, cut_lo)), true);
                }
                Some(copied)
            }
            ScriptMobileAction::Insert(ins) | ScriptMobileAction::InsertWithOffset(ins, _) => {
                let back = match action {
                    ScriptMobileAction::InsertWithOffset(_, n) => n,
                    _ => 0,
                };
                if ins.is_empty() {
                    ctx.memory_mut(|m| m.request_focus(editor_id));
                    return None;
                }
                let before = buf.text.clone();
                let mut undoer = st.undoer();
                undoer.add_undo(&(cur_range, before.clone()));
                let ins_len = ins.chars().count();
                let mut next: String = chars[..lo].iter().collect();
                next.push_str(ins);
                next.extend(&chars[hi..]);
                let new_pos = (lo + ins_len).saturating_sub(back.min(ins_len));
                let next_range = egui::text::CCursorRange::one(egui::text::CCursor::new(new_pos));
                undoer.add_undo(&(next_range, next.clone()));
                buf.text = next.clone();
                buf.edited = Instant::now();
                buf.checked = None;
                st.cursor.set_char_range(Some(next_range));
                st.set_undoer(undoer);
                st.store(ctx, editor_id);
                ctx.memory_mut(|m| m.request_focus(editor_id));
                if let Some(c) = crate::plugin_host::script_docs::diff(&before, &next) {
                    crate::plugin_host::script_docs::changed(r, vec![c]);
                }
                self.game.doc.set_props(
                    "Edit script",
                    vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(next))],
                    Some(format!("source:{r:?}")),
                );
                if web_dom_active {
                    web_dom::mark_external_edit(&dom_script_id, Some((new_pos, new_pos)), true);
                }
                None
            }
        }
    }

    pub fn script_title(&self, r: Ref) -> String {
        match self.game.doc.dom.get_by_ref(r) {
            Some(i) => i.name.clone(),
            None => "Script".to_string(),
        }
    }

    fn dom_ac_kind_badge(kind: autocomplete::ItemKind) -> &'static str {
        match kind {
            autocomplete::ItemKind::Keyword => "K",
            autocomplete::ItemKind::Local => "L",
            autocomplete::ItemKind::Function => "f",
            autocomplete::ItemKind::Method => "M",
            autocomplete::ItemKind::Property => "P",
            autocomplete::ItemKind::Event => "E",
            autocomplete::ItemKind::Service => "S",
            autocomplete::ItemKind::Class => "C",
            autocomplete::ItemKind::Enum | autocomplete::ItemKind::EnumItem => "e",
            autocomplete::ItemKind::Instance => "I",
            autocomplete::ItemKind::Global => "G",
            autocomplete::ItemKind::Field => "F",
            autocomplete::ItemKind::Type => "T",
            autocomplete::ItemKind::Plugin => "P",
            autocomplete::ItemKind::Snippet => "s",
        }
    }

    fn apply_web_dom_events(&mut self, ctx: &egui::Context, r: Ref, editor_id: egui::Id) -> bool {
        let events = web_dom::take_events();
        if events.is_empty() {
            return false;
        }
        let target_id = format!("{r:?}");
        let ac_cfg = autocomplete::Cfg::from_settings();
        let indent_cfg = indent::Cfg::from_settings();
        let mut any_edit = false;
        let mut pending_shortcuts: Vec<String> = Vec::new();

        for ev in events {
            match ev {
                web_dom::DomEvent::Edit {
                    script_id,
                    text,
                    sel_start,
                    sel_end,
                } if script_id == target_id => {
                    let Some(before) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) else {
                        continue;
                    };
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        buf.text = text.clone();
                        buf.edited = Instant::now();
                        buf.checked = None;
                        buf.code_assist.clear_all();
                        let (ln, col) = crate::plugin_host::script_docs::pos_of(&buf.text, sel_start);
                        buf.last_cursor = (ln.max(1) as usize, col.max(1) as usize);
                        let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
                        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(sel_start),
                            egui::text::CCursor::new(sel_end),
                        )));
                        st.store(ctx, editor_id);
                        if ac_cfg.enabled && (ac_cfg.on_type || buf.autocomplete.open) && sel_start == sel_end {
                            let byte_at = byte_of_char(&buf.text, sel_start);
                            buf.autocomplete.refresh(
                                &buf.text,
                                byte_at,
                                Some(&self.game.doc.dom),
                                Some(r),
                                &buf.completions,
                                &ac_cfg,
                                false,
                            );
                        } else {
                            buf.autocomplete.dismiss();
                        }
                    }
                    if let Some(c) = crate::plugin_host::script_docs::diff(&before, &text) {
                        crate::plugin_host::script_docs::changed(r, vec![c]);
                    }
                    self.game.doc.set_props(
                        "Edit script",
                        vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(text))],
                        Some(format!("source:{r:?}")),
                    );
                    self.scripts.last_focused = Some(r);
                    any_edit = true;
                }
                web_dom::DomEvent::Cursor {
                    script_id,
                    sel_start,
                    sel_end,
                } if script_id == target_id => {
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        let (ln, col) = crate::plugin_host::script_docs::pos_of(&buf.text, sel_start);
                        buf.last_cursor = (ln.max(1) as usize, col.max(1) as usize);
                        let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
                        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(sel_start),
                            egui::text::CCursor::new(sel_end),
                        )));
                        st.store(ctx, editor_id);
                        let byte_at = byte_of_char(&buf.text, sel_start);
                        if buf.autocomplete.open && Some(byte_at) != buf.autocomplete.last_cursor {
                            buf.autocomplete.dismiss();
                        }
                    }
                }
                web_dom::DomEvent::Scroll {
                    script_id,
                    top_line,
                } if script_id == target_id => {
                    let font = FontId::monospace(crate::studio_settings::font_px("Studio", "Font"));
                    let row_h = ctx.fonts_mut(|f| f.row_height(&font)).max(1.0);
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        buf.last_scroll_y = (top_line * row_h).max(0.0);
                    }
                }
                web_dom::DomEvent::TriggerAutocomplete {
                    script_id,
                    cursor_char,
                } if script_id == target_id => {
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        let byte_at = byte_of_char(&buf.text, cursor_char);
                        buf.autocomplete.refresh(
                            &buf.text,
                            byte_at,
                            Some(&self.game.doc.dom),
                            Some(r),
                            &buf.completions,
                            &ac_cfg,
                            true,
                        );
                    }
                }
                web_dom::DomEvent::SelectAutocomplete { script_id, index }
                    if script_id == target_id =>
                {
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        if !buf.autocomplete.items.is_empty() {
                            buf.autocomplete.selected = index.min(buf.autocomplete.items.len() - 1);
                        }
                    }
                }
                web_dom::DomEvent::DismissAutocomplete { script_id } if script_id == target_id => {
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        buf.autocomplete.dismiss();
                    }
                }
                web_dom::DomEvent::AcceptAutocomplete { script_id, index }
                    if script_id == target_id =>
                {
                    let mut accepted_after: Option<(String, String, (usize, usize))> = None;
                    if let Some(buf) = self.scripts.bufs.get_mut(&r) {
                        let file_indent = edit_ops::detect_file_indent(&buf.text, &indent_cfg);
                        let indent_unit = file_indent.unit();
                        let before = buf.text.clone();
                        if autocomplete::accept_index(
                            ctx,
                            editor_id,
                            &mut buf.text,
                            &mut buf.autocomplete,
                            index,
                            autocomplete::AcceptKey::Click,
                            &ac_cfg,
                            &indent_unit,
                            &mut buf.active_snippet,
                        ) {
                            buf.completions.clear();
                            buf.edited = Instant::now();
                            buf.checked = None;
                            let new_range = egui::TextEdit::load_state(ctx, editor_id)
                                .and_then(|st| st.cursor.char_range())
                                .map(|cr| (cr.primary.index.0, cr.secondary.index.0))
                                .unwrap_or_else(|| {
                                    let len = buf.text.chars().count();
                                    (len, len)
                                });
                            let (ln, col) =
                                crate::plugin_host::script_docs::pos_of(&buf.text, new_range.0);
                            buf.last_cursor = (ln.max(1) as usize, col.max(1) as usize);
                            accepted_after = Some((before, buf.text.clone(), new_range));
                        }
                    }
                    if let Some((before, after, (cs, ce))) = accepted_after {
                        if let Some(c) = crate::plugin_host::script_docs::diff(&before, &after) {
                            crate::plugin_host::script_docs::changed(r, vec![c]);
                        }
                        self.game.doc.set_props(
                            "Edit script",
                            vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(after))],
                            Some(format!("source:{r:?}")),
                        );
                        web_dom::mark_external_edit(&target_id, Some((cs, ce)), true);
                        any_edit = true;
                    }
                }
                web_dom::DomEvent::ZoomDelta { delta } => {
                    crate::studio_settings::adjust_script_font_pt(delta);
                }
                web_dom::DomEvent::ZoomReset => {
                    crate::studio_settings::reset_script_font_pt();
                }
                web_dom::DomEvent::Shortcut { action } => {
                    pending_shortcuts.push(action);
                }
                web_dom::DomEvent::Focus { focused } => {
                    if focused {
                        self.scripts.last_focused = Some(r);
                        ctx.memory_mut(|m| m.surrender_focus(editor_id));
                    }
                }
                _ => {}
            }
        }

        for act in pending_shortcuts {
            match act.as_str() {
                "save" => self.run_action("save"),
                "play" => self.run_action("play"),
                "global_find" => {
                    self.scripts.global_find.open = true;
                    self.scripts.global_find.focus = true;
                    self.scripts.global_find.last_query_key.clear();
                }
                _ => {}
            }
        }

        any_edit
    }

    pub fn script_tab_ui(&mut self, ui: &mut egui::Ui, r: Ref) {
        self.live_script_opened(r);
        self.live_draft_toolbar(ui,r);
        let Some(_inst) = self.game.doc.dom.get_by_ref(r) else {
            ui.add_space(12.0);
            ui.label(RichText::new("This script is not in the DataModel being shown (it may belong to the edit copy while playing).").color(theme::text_dim()));
            return;
        };
        let remote_cursors = self.live_script_remote_cursors(r);
        let source = match self.game.doc.prop(r, "Source") {
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        let full_name = self.full_name(r);
        let follow_live_source = self.live_script_has_draft(r) == Some(false);
        let base_source = self.live_script_base_source(r);
        let dom_rev = self.game.doc.journal_end() as u64;
        let ca_cfg = code_assist::Cfg::from_settings();
        self.scripts.code_assist.ensure_worker(
            self.game.account.active_id(),
            self.game.account.shared_client(),
            ca_cfg.enabled,
            ui.ctx(),
        );
        let ca_logs = self.scripts.code_assist.poll_events(&mut self.scripts.bufs);
        for msg in ca_logs {
            self.warn(msg);
        }
        let ca_signed_in = self.scripts.code_assist.is_signed_in();
        // A tab on screen is an open ScriptEditorService document.
        if !crate::plugin_host::script_docs::is_open(r) {
            crate::plugin_host::script_docs::open(r, None, true);
        }
        self.scripts.bufs.entry(r).or_insert_with(|| ScriptBuf {
            text: source.clone(),
            analysis: analysis::AnalysisResult::default(),
            show_diags: false,
            checked: None,
            checked_dom_rev: u64::MAX,
            edited: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .unwrap_or_else(Instant::now),
            plugin_diags: Vec::new(),
            plugin_checked: None,
            addon_diags: Vec::new(),
            addon_decorations: Vec::new(),
            addon_checked: None,
            completions: Vec::new(),
            autocomplete: autocomplete::State::default(),
            code_assist: code_assist::BufferState::default(),
            active_snippet: None,
            find: edit_ops::FindState::default(),
            goto_line: edit_ops::GotoLineState::default(),
            fn_spans: Vec::new(),
            fn_spans_for: None,
            color_swatches: Vec::new(),
            color_swatches_for: None,
            color_picker: None,
            diff_lines: HashMap::new(),
            diff_sig: None,
            last_cursor: (1, 1),
            last_scroll_y: 0.0,
            last_content_size: egui::Vec2::ZERO,
            last_code_height: 0.0,
            pending_scroll_y: None,
            touch_select_scroll: TouchSelectScrollState::default(),
            cached_galley: None,
            cached_gutter: None,
            multiline_index: None,
            cached_bracket_pair: None,
            cached_sig_help: None,
            touch_long_press: None,
            touch_long_press_range: None,
            touch_clipboard_rect: None,
            top_right_pill_rect: None,
        });
        let editor_id = egui::Id::new(("script_text", r));
        let web_dom_mode = self.uses_script_dom();
        let web_dom_active = web_dom_mode && !web_dom::is_occluded();
        // Drain edits queued just before an addon took over keyboard input.
        let web_dom_edited = if web_dom_mode || web_dom::active_script() == Some(r) {
            web_dom::ensure_wakeup(ui.ctx());
            self.apply_web_dom_events(ui.ctx(), r, editor_id)
        } else {
            false
        };
        let source = if web_dom_edited {
            match self.game.doc.prop(r, "Source") {
                Some(Variant::String(s)) => s,
                _ => source,
            }
        } else {
            source
        };
        let Some(buf) = self.scripts.bufs.get_mut(&r) else { return };
        let mut goto = self.scripts.goto.get(&r).copied();
        let mut jump_range: Option<std::ops::Range<usize>> = None;
        let mut jump_target: Option<analysis::GotoTarget> = None;
        let focused = ui.ctx().memory(|m| m.has_focus(editor_id));
        let dom_focused = web_dom_mode && web_dom::is_focused();
        // Undo/redo or a script change elsewhere: follow the document.
        if ((!focused && !dom_focused) || follow_live_source) && buf.text != source {
            buf.text = source.clone();
            buf.checked = None;
            buf.autocomplete.dismiss();
            buf.code_assist.clear_all();
            buf.active_snippet = None;
            buf.color_picker = None;
        }
        // Custom `Tab::Script` replacement editor provider (addon seam).
        if let Some((_addon_id, _provider_id, provider_title)) =
            self.ui.addon_host.active_script_provider()
        {
            let cur_text = buf.text.clone();
            let (inst_name, inst_class) = self
                .game
                .doc
                .dom
                .get_by_ref(r)
                .map(|i| (i.name.clone(), i.class.to_string()))
                .unwrap_or_else(|| ("Script".into(), "Script".into()));
            let ref_str = crate::addons::doc_bridge::ref_id(r);
            let mut switch_to_builtin = false;
            egui::Frame::new()
                .fill(theme::panel_dark())
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Custom Editor: {provider_title}"))
                                .small()
                                .strong()
                                .color(theme::select()),
                        );
                        ui.label(
                            RichText::new(&full_name)
                                .small()
                                .color(theme::text_dim()),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Use Built-in Editor").clicked() {
                                switch_to_builtin = true;
                            }
                        });
                    });
                });
            ui.separator();
            if switch_to_builtin {
                self.ui.addon_host.disable_active_script_provider();
                return;
            }
            if let Some(new_src) = self.ui.addon_host.render_script_provider(
                ui,
                &ref_str,
                &inst_name,
                &inst_class,
                &full_name,
                &cur_text,
            ) {
                if new_src != cur_text {
                    if let Some(b) = self.scripts.bufs.get_mut(&r) {
                        b.text = new_src.clone();
                        b.edited = Instant::now();
                        b.checked = None;
                    }
                    self.game.doc.set_props(
                        "Edit Script",
                        vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(new_src))],
                        None,
                    );
                }
            }
            self.apply_addon_doc_commands();
            return;
        }
        // Full Luau + live DataModel static analysis once typing pauses (or when DOM changes).
        let need_analyze = buf.checked.as_deref() != Some(buf.text.as_str())
            || buf.checked_dom_rev != dom_rev;
        if need_analyze && buf.edited.elapsed() > Duration::from_millis(220) {
            buf.analysis =
                analysis::analyze_script(&buf.text, &full_name, Some(&self.game.doc.dom), Some(r));
            buf.checked = Some(buf.text.clone());
            buf.checked_dom_rev = dom_rev;
        }
        if buf.fn_spans_for.as_deref() != Some(buf.text.as_str()) {
            buf.fn_spans = decor::function_spans(&buf.text);
            buf.fn_spans_for = Some(buf.text.clone());
        }
        if buf.color_swatches_for.as_deref() != Some(buf.text.as_str()) {
            buf.color_swatches = color_swatches::find_swatches(&buf.text);
            buf.color_swatches_for = Some(buf.text.clone());
        }
        if let Some(base) = &base_source {
            let sig = (base.len(), buf.text.len());
            if buf.diff_sig != Some(sig) || buf.diff_lines.is_empty() && base != &buf.text {
                buf.diff_lines = decor::compute_line_diff(base, &buf.text);
                buf.diff_sig = Some(sig);
            }
        } else if !buf.diff_lines.is_empty() {
            buf.diff_lines.clear();
            buf.diff_sig = None;
        }
        // Plugins' script analysis callbacks (ScriptEditorService), once
        // typing pauses too.
        let analyze = buf.plugin_checked.as_deref() != Some(buf.text.as_str())
            && buf.edited.elapsed() > Duration::from_millis(250);
        if analyze {
            buf.plugin_checked = Some(buf.text.clone());
            let diags = self
                .plugins
                .with_edit(&mut self.game.doc, |rt| {
                    let lua = &rt.lua;
                    if crate::plugin_host::api::script_editor::has_callbacks(lua).1 {
                        crate::plugin_host::api::script_editor::analyze(lua, r).unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            if let Some(b) = self.scripts.bufs.get_mut(&r) {
                b.plugin_diags = diags;
            }
        }
        // Programmable RusTudio addons' `rustudio.editor.on_change` diagnostics & decorations.
        let script_id = format!("{r:?}");
        let (script_name, script_class) = self
            .game
            .doc
            .dom
            .get_by_ref(r)
            .map(|inst| (inst.name.clone(), inst.class.to_string()))
            .unwrap_or_else(|| (String::from("Script"), String::from("Script")));
        let addon_host_rev = crate::addons::host_sync_rev();
        if self.ui.addon_host.has_script_analysis_handlers() {
            let need_addon_check = self.scripts.bufs.get(&r).is_some_and(|b| {
                let rev_changed = b
                    .addon_checked
                    .as_ref()
                    .is_none_or(|(_, rev)| *rev != addon_host_rev);
                let text_changed = b
                    .addon_checked
                    .as_ref()
                    .is_none_or(|(t, _)| t.as_str() != b.text.as_str());
                rev_changed || (text_changed && b.edited.elapsed() > Duration::from_millis(250))
            });
            if need_addon_check {
                if let Some(txt) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) {
                    let (a_diags, a_decor) = self.ui.addon_host.collect_script_analysis(
                        &script_id,
                        &script_name,
                        &script_class,
                        &txt,
                    );
                    if let Some(b) = self.scripts.bufs.get_mut(&r) {
                        b.addon_diags = a_diags;
                        b.addon_decorations = a_decor;
                        b.addon_checked = Some((txt, addon_host_rev));
                    }
                }
            }
        } else if let Some(b) = self.scripts.bufs.get_mut(&r) {
            if !b.addon_diags.is_empty() || !b.addon_decorations.is_empty() {
                b.addon_diags.clear();
                b.addon_decorations.clear();
                b.addon_checked = None;
            }
        }

        let script_bindings = self.ui.shortcuts.script_editor_bindings().to_vec();
        let addon_cursor_style = self.ui.addon_host.editor_cursor_style();
        let addon_status_badge = self.ui.addon_host.editor_status_badge();
        let has_addon_key_handlers = self.ui.addon_host.has_script_key_handlers();
        let has_addon_hover_handlers = self.ui.addon_host.has_script_hover_handlers();
        let has_addon_completion_handlers = self.ui.addon_host.has_script_completion_handlers();

        // Phase 2B: `rustudio.editor.on_key` modal keymap / editing hook (runs ahead of
        // edit_ops, auto-indent, and TextEdit when the script editor has focus and
        // autocomplete is not open).
        let mut addon_key_changed = false;
        let mut addon_key_moved_cursor = false;
        let mut addon_open_find = false;
        if focused && has_addon_key_handlers {
            let ac_open = self.scripts.bufs.get(&r).is_some_and(|b| b.autocomplete.open);
            let snippet_active = self
                .scripts
                .bufs
                .get(&r)
                .is_some_and(|b| b.active_snippet.is_some());
            if !ac_open && !snippet_active {
                let raw_events: Vec<(usize, egui::Event)> = ui.ctx().input(|inp| {
                    let mods = inp.modifiers;
                    let _ = mods;
                    inp.events
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, ev)| match ev {
                            egui::Event::Text(_) => Some((idx, ev.clone())),
                            egui::Event::Key { pressed: true, .. } => Some((idx, ev.clone())),
                            _ => None,
                        })
                        .collect()
                });
                let cur_mods = ui.ctx().input(|inp| inp.modifiers);
                // Detect if any Text event is present so plain printable Key events don't double-fire.
                let has_text_event = raw_events
                    .iter()
                    .any(|(_, e)| matches!(e, egui::Event::Text(s) if !s.is_empty()));
                let mut consumed_indices: Vec<usize> = Vec::new();
                let mut suppress_printable_keys = false;
                let mut suppress_text_events = false;

                for (ev_idx, ev) in &raw_events {
                    let (is_text, key_name, text_str, ctrl, shift, alt, cmd) = match ev {
                        egui::Event::Text(s) if !s.is_empty() => {
                            if suppress_text_events {
                                consumed_indices.push(*ev_idx);
                                continue;
                            }
                            (
                                true,
                                String::new(),
                                s.clone(),
                                cur_mods.ctrl,
                                cur_mods.shift,
                                cur_mods.alt,
                                cur_mods.command,
                            )
                        }
                        egui::Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } => {
                            let is_special = matches!(
                                key,
                                egui::Key::Escape
                                    | egui::Key::Enter
                                    | egui::Key::Tab
                                    | egui::Key::Backspace
                                    | egui::Key::Delete
                                    | egui::Key::ArrowLeft
                                    | egui::Key::ArrowRight
                                    | egui::Key::ArrowUp
                                    | egui::Key::ArrowDown
                                    | egui::Key::Home
                                    | egui::Key::End
                                    | egui::Key::PageUp
                                    | egui::Key::PageDown
                            ) || modifiers.ctrl
                                || modifiers.alt
                                || modifiers.command;
                            if !is_special && has_text_event {
                                continue;
                            }
                            (
                                false,
                                format!("{key:?}"),
                                String::new(),
                                modifiers.ctrl,
                                modifiers.shift,
                                modifiers.alt,
                                modifiers.command,
                            )
                        }
                        _ => continue,
                    };

                    let Some(cur_text) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) else {
                        break;
                    };
                    let (cursor_byte, anchor_byte) =
                        load_cursor_bytes(ui.ctx(), editor_id, &cur_text);
                    let (line_i, col_i) = crate::plugin_host::script_docs::pos_of(
                        &cur_text,
                        cur_text[..cursor_byte].chars().count(),
                    );
                    let key_ev = crate::addons::host::ScriptKeyEvent {
                        script_id: &script_id,
                        is_text,
                        key: &key_name,
                        text: &text_str,
                        ctrl,
                        shift,
                        alt,
                        command: cmd,
                        source: &cur_text,
                        cursor_byte,
                        anchor_byte,
                        line: line_i.max(1) as usize,
                        col: col_i.max(1) as usize,
                    };
                    let outcome = self.ui.addon_host.dispatch_script_key(&key_ev);
                    if outcome.consumed {
                        consumed_indices.push(*ev_idx);
                        if is_text {
                            suppress_printable_keys = true;
                        } else {
                            suppress_text_events = true;
                        }
                    }
                    if outcome.open_find {
                        addon_open_find = true;
                    }
                    if !outcome.edits.is_empty() || outcome.cursor.is_some() {
                        if let Some(b) = self.scripts.bufs.get_mut(&r) {
                            let mut st =
                                egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
                            if !outcome.edits.is_empty() {
                                let snap = b.text.clone();
                                edit_ops::push_undo(&mut st, &snap, anchor_byte, cursor_byte);
                                apply_addon_text_edits(&mut b.text, &outcome.edits);
                                addon_key_changed = true;
                                b.edited = Instant::now();
                                b.active_snippet = None;
                            }
                            if let Some((pri_b, sec_b)) = outcome.cursor {
                                let pri_c = byte_to_clamped_char(&b.text, pri_b);
                                let sec_c = byte_to_clamped_char(&b.text, sec_b);
                                let range = if pri_c == sec_c {
                                    egui::text::CCursorRange::one(egui::text::CCursor::new(pri_c))
                                } else {
                                    egui::text::CCursorRange::two(
                                        egui::text::CCursor::new(sec_c),
                                        egui::text::CCursor::new(pri_c),
                                    )
                                };
                                st.cursor.set_char_range(Some(range));
                                if outcome.scroll_to_cursor {
                                    addon_key_moved_cursor = true;
                                }
                            }
                            st.store(ui.ctx(), editor_id);
                        }
                    }
                }

                if !consumed_indices.is_empty() || suppress_printable_keys || suppress_text_events {
                    ui.ctx().input_mut(|inp| {
                        let mut idx = 0usize;
                        inp.events.retain(|ev| {
                            let cur = idx;
                            idx += 1;
                            if consumed_indices.contains(&cur) {
                                return false;
                            }
                            if suppress_printable_keys
                                && matches!(
                                    ev,
                                    egui::Event::Key {
                                        pressed: true,
                                        modifiers,
                                        ..
                                    } if !modifiers.ctrl && !modifiers.alt && !modifiers.command
                                )
                            {
                                return false;
                            }
                            if suppress_text_events && matches!(ev, egui::Event::Text(_)) {
                                return false;
                            }
                            true
                        });
                    });
                    // Refresh cursor style & badge immediately after key dispatch!
                    ui.ctx().request_repaint();
                }
            }
        }
        // Refresh cursor style & status badge after any on_key state change.
        let addon_cursor_style = if has_addon_key_handlers {
            self.ui.addon_host.editor_cursor_style()
        } else {
            addon_cursor_style
        };
        let addon_status_badge = if has_addon_key_handlers {
            self.ui.addon_host.editor_status_badge()
        } else {
            addon_status_badge
        };

        let Some(buf) = self.scripts.bufs.get_mut(&r) else { return };
        if addon_open_find {
            buf.find.open = true;
            buf.find.focus_query = true;
        }

        let mut all_diags = buf.analysis.diags.clone();
        for (line, msg) in &buf.plugin_diags {
            let ln = (*line).max(1) as usize;
            all_diags.push(runtime::ScriptDiag {
                severity: runtime::DiagSeverity::Error,
                line: ln,
                col: 1,
                end_line: ln,
                end_col: 1,
                message: msg.clone(),
            });
        }
        for ad in &buf.addon_diags {
            all_diags.push(runtime::ScriptDiag {
                severity: if ad.is_error {
                    runtime::DiagSeverity::Error
                } else {
                    runtime::DiagSeverity::Warning
                },
                line: ad.line.max(1),
                col: ad.col.max(1),
                end_line: ad.end_line.max(ad.line.max(1)),
                end_col: ad.end_col.max(1),
                message: ad.message.clone(),
            });
        }
        all_diags.sort_by_key(|d| (d.line, d.col, matches!(d.severity, runtime::DiagSeverity::Warning)));
        let error_count = all_diags
            .iter()
            .filter(|d| d.severity == runtime::DiagSeverity::Error)
            .count();
        let warning_count = all_diags
            .iter()
            .filter(|d| d.severity == runtime::DiagSeverity::Warning)
            .count();
        if all_diags.is_empty() {
            buf.show_diags = false;
        }

        // Studio Settings > Script Editor > Font, Theme, Wrap, Auto-Indent, Pairs, Autocomplete.
        let font = FontId::monospace(crate::studio_settings::font_px("Studio", "Font"));
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, ' ')).max(6.0);
        let wrap = crate::studio_settings::flag("Studio", "Text Wrapping", false);
        let script_theme = ResolvedScriptTheme::active();
        let bg = script_theme.background;
        let mut indent_cfg = indent::Cfg::from_settings();
        let file_indent = edit_ops::detect_file_indent(&buf.text, &indent_cfg);
        indent_cfg.spaces = file_indent.spaces;
        indent_cfg.width = file_indent.width;
        let pairs_cfg = pairs::Cfg::from_settings();
        let ac_cfg = autocomplete::Cfg::from_settings();
        let ac_colors = autocomplete::ThemeColors::from_settings();
        let indent_unit = file_indent.unit();

        let total_lines = buf.text.split('\n').count().max(1);
        let mut open_global_find = false;

        let mut line_sev: HashMap<usize, runtime::DiagSeverity> = HashMap::new();
        for d in &all_diags {
            line_sev
                .entry(d.line)
                .and_modify(|s| {
                    if d.severity == runtime::DiagSeverity::Error {
                        *s = runtime::DiagSeverity::Error;
                    }
                })
                .or_insert(d.severity);
        }
        let mut changed = addon_key_changed;
        let pre_ca_text = buf.text.clone();
        let mut ca_footer_trigger = false;

        // Normalize mobile OS smart punctuation (iOS curly quotes “” / ‘’ and
        // double-hyphen em-dash —) into plain ASCII Luau punctuation before
        // auto-pairs, shortcuts, and TextEdit consume the events.
        if focused {
            let normalize = |s: &mut String| {
                if s.bytes().any(|b| b >= 0x80) {
                    *s = s
                        .replace('\u{200B}', "")
                        .replace(['\u{201C}', '\u{201D}', '\u{201E}', '\u{201F}'], "\"")
                        .replace(['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'], "'")
                        .replace('\u{2014}', "--")
                        .replace('\u{2013}', "-");
                }
            };
            ui.ctx().input_mut(|i| {
                for ev in &mut i.events {
                    match ev {
                        egui::Event::Text(s) => normalize(s),
                        egui::Event::Ime(egui::ImeEvent::Commit(s)) => normalize(s),
                        _ => {}
                    }
                }
            });
        }

        // 1. Autocomplete shortcuts (Ctrl+Space, Up/Down, Tab/Enter accept, Esc)
        let ac_action = if focused {
            autocomplete::handle_keys(
                ui.ctx(),
                editor_id,
                &mut buf.text,
                &mut buf.autocomplete,
                &ac_cfg,
                &indent_unit,
                &mut buf.active_snippet,
            )
        } else {
            autocomplete::KeyAction::None
        };
        if ac_action == autocomplete::KeyAction::Accepted {
            changed = true;
            buf.edited = Instant::now();
            buf.completions.clear();
        }

        // 1.5 Active snippet tabstop navigation (Tab / Shift+Tab / Esc) ahead of edit_ops & indent
        let snippet_navigated = if focused {
            snippets::handle_keys(ui.ctx(), editor_id, &buf.text, &mut buf.active_snippet)
        } else {
            false
        };

        // 1.6 Roblox Studio Code Assist shortcuts (`Alt+\` invoke, `Tab` accept, `Esc` dismiss).
        // Runs after standard autocomplete & snippets so autocomplete retains Tab priority when open.
        let ca_action = if focused && !snippet_navigated {
            code_assist::handle_keys(
                ui.ctx(),
                editor_id,
                &mut buf.text,
                &mut buf.code_assist,
                &ca_cfg,
                buf.autocomplete.open,
                buf.active_snippet.is_some(),
            )
        } else {
            code_assist::KeyAction::None
        };
        if ca_action == code_assist::KeyAction::Accepted {
            changed = true;
            buf.edited = Instant::now();
            buf.autocomplete.dismiss();
        }

        // 2. Daily editing shortcuts (matched dynamically against shortcuts.script_editor_bindings())
        let shortcut = if focused {
            edit_ops::handle_shortcuts(ui.ctx(), editor_id, &mut buf.text, file_indent, &script_bindings)
        } else {
            edit_ops::ShortcutOutcome::default()
        };
        if shortcut.text_changed {
            changed = true;
            buf.edited = Instant::now();
            buf.active_snippet = None;
        }
        if shortcut.open_find || shortcut.open_replace {
            buf.find.open = true;
            buf.find.focus_query = true;
            if shortcut.open_replace {
                buf.find.show_replace = true;
            }
            // Pre-fill Find query with current single-line selection if non-empty.
            if let Some(st) = egui::TextEdit::load_state(ui.ctx(), editor_id) {
                if let Some(cr) = st.cursor.char_range() {
                    let (a, b) = (cr.primary.index.0.min(cr.secondary.index.0), cr.primary.index.0.max(cr.secondary.index.0));
                    if b > a {
                        let sel: String = buf.text.chars().skip(a).take(b - a).collect();
                        if !sel.contains('\n') && sel.len() <= 80 {
                            buf.find.query = sel;
                        }
                    }
                }
            }
        }
        if shortcut.open_global_find {
            open_global_find = true;
        }
        if shortcut.open_goto_line {
            buf.goto_line.open = true;
            buf.goto_line.focus = true;
            buf.goto_line.input.clear();
        }
        let f12_goto = shortcut.goto_definition;
        let mut req_format_document = shortcut.format_document;
        let req_close_tab = shortcut.close_tab;
        let req_next_tab = shortcut.next_tab;

        // 3. Studio's auto-indent, auto-`end` & auto-closing pairs
        let indented = focused
            && !snippet_navigated
            && indent::handle_keys_with_pairs(ui.ctx(), editor_id, &mut buf.text, &indent_cfg, &pairs_cfg);
        if indented {
            changed = true;
            buf.edited = Instant::now();
            buf.active_snippet = None;
        }

        // Compute active Find matches & bracket match pair for this frame's layout.
        let search_matches = if buf.find.open && !buf.find.query.is_empty() {
            edit_ops::find_matches(&buf.text, &buf.find)
        } else {
            Vec::new()
        };
        let active_match = if search_matches.is_empty() {
            None
        } else {
            Some(buf.find.current % search_matches.len())
        };
        let pre_text_len = buf.text.len();
        let pre_text_hash = hash_str_u64(&buf.text);
        let pre_cursor_byte = egui::TextEdit::load_state(ui.ctx(), editor_id)
            .and_then(|st| st.cursor.char_range())
            .map(|cr| {
                buf.text
                    .char_indices()
                    .nth(cr.primary.index.0)
                    .map_or(buf.text.len(), |(idx, _)| idx)
            });
        let bracket_pair = if let Some((len, hash, cb, ref cached)) = buf.cached_bracket_pair {
            if len == pre_text_len && hash == pre_text_hash && cb == pre_cursor_byte {
                cached.clone()
            } else {
                let computed = pre_cursor_byte.and_then(|pos| {
                    cursor_could_match_pair(&buf.text, pos)
                        .then(|| decor::matching_pair(&buf.text, pos))
                        .flatten()
                });
                buf.cached_bracket_pair =
                    Some((pre_text_len, pre_text_hash, pre_cursor_byte, computed.clone()));
                computed
            }
        } else {
            let computed = pre_cursor_byte.and_then(|pos| {
                cursor_could_match_pair(&buf.text, pos)
                    .then(|| decor::matching_pair(&buf.text, pos))
                    .flatten()
            });
            buf.cached_bracket_pair =
                Some((pre_text_len, pre_text_hash, pre_cursor_byte, computed.clone()));
            computed
        };

        // ----------------------------------------- Code Canvas + Overview Ruler + Bottom Problems Drawer + Status Footer
        let mobile = cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui();
        let touch_editor = mobile || rustudio_core::rustudio_settings::touch_device();
        let touch_scroll_mode = touch_editor && !self.mobile_ui.script_touch_select;
        let desktop_touch_chrome = touch_editor && !rustudio_core::rustudio_settings::mobile_ui();
        let zoom = ui.ctx().zoom_factor().max(0.5);
        let ime_h_raw = crate::android_bridge::ime_height_dp(ui.ctx().pixels_per_point());
        let ime_h = crate::android_bridge::scale_ime_height_for_zoom(ime_h_raw, zoom);
        let screen_rect = ui.ctx().content_rect();
        let ime_visible_bottom = if ime_h > 0.0 {
            (screen_rect.bottom() - ime_h - 4.0).max(screen_rect.top() + 56.0)
        } else {
            screen_rect.bottom()
        };
        let mut full_avail = ui.available_rect_before_wrap();
        if ime_h > 0.0 {
            full_avail.max.y = full_avail.max.y.min(ime_visible_bottom).max(full_avail.min.y + 40.0);
        }
        let show_desktop_touch_bar = desktop_touch_chrome && !web_dom_mode && ime_h > 0.0;
        let desktop_touch_bar_rect = if show_desktop_touch_bar {
            let (ed_rect, bar_rect) = script_bottom_toolbar_split(full_avail);
            full_avail = ed_rect;
            Some(bar_rect)
        } else {
            None
        };
        let compact_mobile = (mobile || show_desktop_touch_bar) && full_avail.height() < 180.0;
        let footer_h = if compact_mobile { 0.0 } else { 22.0 };
        let problems_h = if !compact_mobile && buf.show_diags && !all_diags.is_empty() {
            140.0_f32.min((full_avail.height() - footer_h - 60.0).max(0.0))
        } else {
            0.0
        };
        let canvas_bottom = (full_avail.max.y - footer_h - problems_h).max(full_avail.min.y + 40.0);
        let canvas_rect = egui::Rect::from_min_max(
            full_avail.min,
            egui::pos2(full_avail.max.x, canvas_bottom),
        );
        let problems_rect = egui::Rect::from_min_max(
            egui::pos2(full_avail.min.x, canvas_bottom),
            egui::pos2(full_avail.max.x, (full_avail.max.y - footer_h).max(canvas_bottom)),
        );
        let footer_rect = egui::Rect::from_min_max(
            egui::pos2(full_avail.min.x, problems_rect.max.y),
            full_avail.max,
        );
        ui.painter().rect_filled(canvas_rect, 0.0, bg);
        let ruler_w = if mobile { 15.0 } else { 14.0 };
        let code_rect = egui::Rect::from_min_max(
            canvas_rect.min,
            egui::pos2((canvas_rect.max.x - ruler_w).max(canvas_rect.min.x + 80.0), canvas_rect.max.y),
        );
        let ruler_rect = egui::Rect::from_min_max(
            egui::pos2(code_rect.max.x, canvas_rect.min.y),
            canvas_rect.max,
        );

        let center_y_for = |line: usize| -> f32 {
            let total_h = (total_lines as f32 * row_h).max(code_rect.height());
            let max_scroll = (total_h - code_rect.height()).max(0.0);
            (((line.saturating_sub(1) as f32) + 0.5) * row_h - code_rect.height() * 0.5)
                .clamp(0.0, max_scroll)
        };
        if let Some(line) = goto {
            buf.pending_scroll_y = Some(center_y_for(line));
        }

        let mut caret_rect: Option<egui::Rect> = None;
        let mut galley_pos: Option<egui::Pos2> = None;
        let mut scroll_clip: Option<egui::Rect> = None;
        let mut sel_bounds: Option<egui::Rect> = None;
        let mut has_selection = false;
        let mut script_had_focus = focused;
        let mut pending_toolbar_action: Option<ScriptToolbarAction> = None;
        let mut hover_card_data: Option<(egui::Pos2, Option<analysis::HoverInfo>, Vec<runtime::ScriptDiag>)> = None;
        let mut addon_hover_query: Option<(egui::Pos2, usize, usize, usize, String)> = None;
        let mut clicked_color_swatch: Option<(usize, egui::Rect)> = None;
        let swatch_size = color_swatches::swatch_size_for_row(row_h);
        let swatch_slot_w = color_swatches::swatch_slot_width(swatch_size);
        let frame_nr = ui.ctx().cumulative_frame_nr();
        let (local_can_undo, local_can_redo) = egui::TextEdit::load_state(ui.ctx(), editor_id)
            .map(|st| {
                let len = buf.text.chars().count();
                let cr = st
                    .cursor
                    .char_range()
                    .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(len)));
                let cur = (cr, buf.text.clone());
                let u = st.undoer();
                (u.has_undo(&cur), u.has_redo(&cur))
            })
            .unwrap_or((false, false));

        // Ctrl+Scroll (over the script editor) and Ctrl+= / Ctrl+- / Ctrl+0 (when focused)
        // adjust the Script Editor font size instead of zooming the entire Studio window.
        // Skip pinch-zoom while touch Text Select mode is active so selecting with one
        // finger and scrolling with a second finger never rescales the editor font.
        let pointer_in_code = ui.input(|i| {
            i.pointer
                .hover_pos()
                .or_else(|| i.pointer.latest_pos())
                .is_some_and(|p| code_rect.contains(p))
        });
        if pointer_in_code && !(touch_editor && self.mobile_ui.script_touch_select) {
            let z = ui.input(|i| i.zoom_delta());
            if (z - 1.0).abs() > 1e-3 {
                let steps = if z > 1.0 { 1.0 } else { -1.0 };
                crate::studio_settings::adjust_script_font_pt(steps);
            }
        }
        if focused {
            let mut font_zoom_delta = 0.0f64;
            let mut font_zoom_reset = false;
            ui.input_mut(|i| {
                let cmd = egui::Modifiers::COMMAND;
                if i.consume_key(cmd, egui::Key::Plus) || i.consume_key(cmd, egui::Key::Equals) {
                    font_zoom_delta += 1.0;
                }
                if i.consume_key(cmd, egui::Key::Minus) {
                    font_zoom_delta -= 1.0;
                }
                if i.consume_key(cmd, egui::Key::Num0) {
                    font_zoom_reset = true;
                }
            });
            if font_zoom_reset {
                crate::studio_settings::reset_script_font_pt();
            } else if font_zoom_delta != 0.0 {
                crate::studio_settings::adjust_script_font_pt(font_zoom_delta);
            }
        }

        if web_dom_mode && buf.find.open {
            web_dom::request_open_find();
            buf.find.open = false;
        }

        let (content_h, viewport_h) = if web_dom_active {
            buf.touch_select_scroll.reset();
            let _ = ui.allocate_rect(code_rect, egui::Sense::hover());
            buf.last_code_height = code_rect.height();
            (
                (total_lines as f32 * row_h).max(code_rect.height()),
                code_rect.height().max(1.0),
            )
        } else {
        let mut code_ui = ui.new_child(egui::UiBuilder::new().max_rect(code_rect));
        // Hide ScrollArea's duplicate native vertical bar; the unified right-edge
        // overview scrollbar (`paint_overview_ruler`) handles thumb dragging + ticks.
        let scroll_salt = ("script_scroll", r);
        let scroll_id = code_ui.make_persistent_id(scroll_salt);
        let mut scroll_area = egui::ScrollArea::both()
            .auto_shrink([false, false])
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .id_salt(scroll_salt);
        if touch_scroll_mode {
            scroll_area = scroll_area.scroll_source(egui::scroll_area::ScrollSource::ALL);
        } else if touch_editor {
            scroll_area = scroll_area.scroll_source(egui::scroll_area::ScrollSource::SCROLL_BAR);
        }
        // In touch Text Select mode, allow scrolling with a second finger while
        // the first finger stays held down dragging/extending the selection.
        let (two_finger_scroll, two_finger_select_pos) = if touch_editor
            && self.mobile_ui.script_touch_select
            && buf.color_picker.is_none()
            && !buf.autocomplete.open
        {
            let (touch_events, any_touches) = code_ui.input(|i| {
                let evs: Vec<(egui::TouchId, egui::TouchPhase, egui::Pos2)> = i
                    .events
                    .iter()
                    .filter_map(|e| match *e {
                        egui::Event::Touch { id, phase, pos, .. } => Some((id, phase, pos)),
                        _ => None,
                    })
                    .collect();
                (evs, i.any_touches())
            });
            let clip_ov = buf.touch_clipboard_rect;
            let pill_ov = buf.top_right_pill_rect;
            buf.touch_select_scroll.update(
                &touch_events,
                any_touches,
                code_rect,
                canvas_rect,
                |p| clip_ov.is_some_and(|r| r.contains(p)) || pill_ov.is_some_and(|r| r.contains(p)),
            )
        } else {
            buf.touch_select_scroll.reset();
            (egui::Vec2::ZERO, None)
        };
        let mut active_scroll_y = buf.pending_scroll_y.unwrap_or(buf.last_scroll_y);
        if let Some(sy) = buf.pending_scroll_y.take() {
            scroll_area = scroll_area.vertical_scroll_offset(sy);
        } else if two_finger_scroll != egui::Vec2::ZERO {
            let cur_off = egui::scroll_area::State::load(code_ui.ctx(), scroll_id)
                .map(|s| s.offset)
                .unwrap_or(egui::vec2(0.0, buf.last_scroll_y));
            let est_content_h = buf.last_content_size.y.max(total_lines as f32 * row_h);
            let max_y = (est_content_h - code_rect.height()).max(0.0);
            let next_y = (cur_off.y - two_finger_scroll.y).clamp(0.0, max_y);
            let next_x = if wrap {
                0.0
            } else {
                let max_x = (buf.last_content_size.x - code_rect.width()).max(0.0);
                (cur_off.x - two_finger_scroll.x).clamp(0.0, max_x)
            };
            scroll_area = scroll_area
                .vertical_scroll_offset(next_y)
                .horizontal_scroll_offset(next_x);
            active_scroll_y = next_y;
            code_ui.ctx().request_repaint();
        }
        let scroll_out = scroll_area
            .show(&mut code_ui, |ui| {
                scroll_clip = Some(ui.clip_rect());
                ui.horizontal_top(|ui| {
                    // Line numbers + Team Create draft diff gutter (coalesced by color & cached across frames).
                    let lines = buf.text.split('\n').count().max(1);
                    let digits = lines.to_string().len().max(2);
                    let caret_line = Some(buf.last_cursor.0);
                    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
                    let atlas_gen = ui.ctx().fonts(|f| f.font_atlas_generation());
                    let font_pack_rev = rustudio_engine::ti::font_pack_rev();
                    let gutter_key = {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        lines.hash(&mut h);
                        caret_line.hash(&mut h);
                        font.size.to_bits().hash(&mut h);
                        ppp_bits.hash(&mut h);
                        atlas_gen.hash(&mut h);
                        font_pack_rev.hash(&mut h);
                        script_theme.gutter_fg.to_array().hash(&mut h);
                        script_theme.gutter_active_fg.to_array().hash(&mut h);
                        theme::error().to_array().hash(&mut h);
                        theme::warn().to_array().hash(&mut h);
                        let mut sev_entries: Vec<(usize, u8)> = line_sev
                            .iter()
                            .map(|(&ln, s)| (ln, match s {
                                runtime::DiagSeverity::Error => 1u8,
                                runtime::DiagSeverity::Warning => 2u8,
                            }))
                            .collect();
                        sev_entries.sort_unstable();
                        sev_entries.hash(&mut h);
                        h.finish()
                    };
                    let galley = if let Some((k, ref g)) = buf.cached_gutter {
                        if k == gutter_key {
                            Arc::clone(g)
                        } else {
                            let g = build_gutter_galley(ui, lines, digits, caret_line, &line_sev, &font, &script_theme);
                            buf.cached_gutter = Some((gutter_key, Arc::clone(&g)));
                            g
                        }
                    } else {
                        let g = build_gutter_galley(ui, lines, digits, caret_line, &line_sev, &font, &script_theme);
                        buf.cached_gutter = Some((gutter_key, Arc::clone(&g)));
                        g
                    };
                    let (rect, gutter_resp) = ui.allocate_exact_size(
                        egui::vec2(galley.size().x + 14.0, galley.size().y.max(row_h)),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(rect, 0.0, script_theme.gutter_bg);
                    ui.painter()
                        .galley(rect.min + egui::vec2(5.0, 2.0), galley, script_theme.gutter_fg);
                    decor::paint_diff_gutter(
                        ui.painter(),
                        rect,
                        rect.min.y + 2.0,
                        row_h,
                        &buf.diff_lines,
                        &script_theme.decor,
                    );
                    // Paint addon gutter markers (`rustudio.editor.on_change` decorations).
                    for dec in &buf.addon_decorations {
                        if let Some(col) = dec.gutter_color {
                            if dec.line >= 1 && dec.line <= lines {
                                let cy = rect.min.y + 2.0 + (dec.line - 1) as f32 * row_h + row_h * 0.5;
                                ui.painter()
                                    .circle_filled(egui::pos2(rect.min.x + 3.5, cy), 2.8, col);
                            }
                        }
                    }
                    if gutter_resp.hovered() {
                        if let Some(pos) = ui.ctx().pointer_hover_pos() {
                            let hovered_line = (((pos.y - rect.min.y - 2.0) / row_h).floor().max(0.0) as usize) + 1;
                            let line_diags: Vec<runtime::ScriptDiag> = all_diags
                                .iter()
                                .filter(|d| d.line == hovered_line)
                                .cloned()
                                .collect();
                            let dec_tip = buf
                                .addon_decorations
                                .iter()
                                .find(|d| d.line == hovered_line && d.tooltip.is_some())
                                .and_then(|d| d.tooltip.as_ref())
                                .map(|tip| analysis::HoverInfo {
                                    title: tip.clone(),
                                    detail: None,
                                    goto: None,
                                });
                            if !line_diags.is_empty() || dec_tip.is_some() {
                                hover_card_data = Some((pos, dec_tip, line_diags));
                            }
                        }
                    }

                    let is_large_script = buf.text.len() > LARGE_SCRIPT_HIGHLIGHT_BYTES;
                    if is_large_script {
                        buf.color_swatches.clear();
                        buf.color_swatches_for = None;
                        let needs_index = buf.multiline_index.as_ref().is_none_or(|idx| {
                            idx.text_len != pre_text_len || idx.text_hash != pre_text_hash
                        });
                        if needs_index {
                            buf.multiline_index =
                                Some(MultilineIndex::build(&buf.text, pre_text_hash));
                        }
                    } else {
                        buf.multiline_index = None;
                        if buf.color_swatches_for.as_deref() != Some(buf.text.as_str()) {
                            buf.color_swatches = color_swatches::find_swatches(&buf.text);
                            buf.color_swatches_for = Some(buf.text.clone());
                        }
                    }
                    let pre_swatch_starts: Vec<usize> =
                        buf.color_swatches.iter().map(|s| s.range.start).collect();
                    let pre_edit_text = if buf.active_snippet.is_some() {
                        Some(buf.text.clone())
                    } else {
                        None
                    };
                    let layout_meta_hash = {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        wrap.hash(&mut h);
                        font.size.to_bits().hash(&mut h);
                        ppp_bits.hash(&mut h);
                        atlas_gen.hash(&mut h);
                        font_pack_rev.hash(&mut h);
                        swatch_slot_w.to_bits().hash(&mut h);
                        script_theme.background.to_array().hash(&mut h);
                        script_theme.style_for(Tok::Plain).color.to_array().hash(&mut h);
                        script_theme.style_for(Tok::Keyword).color.to_array().hash(&mut h);
                        script_theme.style_for(Tok::Str).color.to_array().hash(&mut h);
                        script_theme.style_for(Tok::Comment).color.to_array().hash(&mut h);
                        script_theme.search_match_bg.to_array().hash(&mut h);
                        script_theme.search_active_bg.to_array().hash(&mut h);
                        script_theme.bracket_match_bg.to_array().hash(&mut h);
                        for d in &all_diags {
                            d.line.hash(&mut h);
                            d.col.hash(&mut h);
                            d.end_col.hash(&mut h);
                            std::mem::discriminant(&d.severity).hash(&mut h);
                        }
                        if let Some((b1, b2)) = &bracket_pair {
                            (b1.start, b1.end, b2.start, b2.end).hash(&mut h);
                        }
                        for m in &search_matches {
                            (m.start, m.end).hash(&mut h);
                        }
                        active_match.hash(&mut h);
                        h.finish()
                    };
                    let mut cached_galley = buf.cached_galley.take();
                    let mut multiline_index = buf.multiline_index.take();
                    let viewport_h_for_window = code_rect.height();
                    let mut layouter = |ui: &egui::Ui,
                                        text: &dyn egui::TextBuffer,
                                        wrap_w: f32|
                     -> Arc<egui::Galley> {
                        let s = text.as_str();
                        let s_hash = hash_str_u64(s);
                        let same_as_pre = s.len() == pre_text_len && s_hash == pre_text_hash;
                        let s_large = s.len() > LARGE_SCRIPT_HIGHLIGHT_BYTES;
                        let dynamic_starts;
                        let starts: &[usize] = if s_large {
                            &[]
                        } else if same_as_pre {
                            &pre_swatch_starts
                        } else {
                            dynamic_starts = color_swatches::find_swatch_starts(s);
                            &dynamic_starts
                        };
                        let win_opt: Option<HighlightWindow> = if s_large {
                            let idx = match multiline_index.as_ref() {
                                Some(idx) if idx.text_len == s.len() && idx.text_hash == s_hash => {
                                    idx
                                }
                                _ => {
                                    multiline_index = Some(MultilineIndex::build(s, s_hash));
                                    multiline_index.as_ref().unwrap()
                                }
                            };
                            Some(idx.window_for_viewport(
                                s.len(),
                                active_scroll_y,
                                viewport_h_for_window,
                                row_h,
                            ))
                        } else {
                            None
                        };
                        let key = {
                            use std::hash::{Hash, Hasher};
                            let mut h = std::collections::hash_map::DefaultHasher::new();
                            layout_meta_hash.hash(&mut h);
                            s.len().hash(&mut h);
                            s_hash.hash(&mut h);
                            if wrap {
                                wrap_w.to_bits().hash(&mut h);
                            }
                            if let Some(w) = win_opt {
                                (w.start_line, w.end_line).hash(&mut h);
                            }
                            starts.hash(&mut h);
                            h.finish()
                        };
                        if let Some((k, ref g)) = cached_galley {
                            if k == key {
                                return Arc::clone(g);
                            }
                        }
                        let pre_starts_slice = if s_large {
                            multiline_index.as_ref().map(|idx| idx.line_starts.as_slice())
                        } else {
                            None
                        };
                        let mut job = highlight_with_theme_and_swatches_windowed(
                            s,
                            &all_diags,
                            bracket_pair.as_ref(),
                            &search_matches,
                            active_match,
                            starts,
                            swatch_slot_w,
                            font.clone(),
                            &script_theme,
                            win_opt,
                            pre_starts_slice,
                        );
                        if wrap {
                            job.wrap.max_width = wrap_w;
                        }
                        let g = ui.fonts_mut(|f| f.layout_job(job));
                        cached_galley = Some((key, Arc::clone(&g)));
                        g
                    };
                    let out = egui::TextEdit::multiline(&mut buf.text)
                        .id(editor_id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(lines.max(24))
                        // Keep focus until modal addons can handle Escape.
                        .event_filter(egui::EventFilter {
                            tab: true,
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            escape: has_addon_key_handlers,
                        })
                        .drag_to_select(if touch_editor { Some(self.mobile_ui.script_touch_select) } else { None })
                        .layouter(&mut layouter)
                        .show(ui);
                    buf.cached_galley = cached_galley;
                    buf.multiline_index = multiline_index;
                    let resp = out.response.response;
                    let mut effective_cursor_range = out.cursor_range;
                    if resp.has_focus() || resp.clicked() || resp.secondary_clicked() {
                        script_had_focus = true;
                    }
                    // Tapping inside the code in scroll mode or typing clears any
                    // temporary IME suppression from disabling Text Select mode.
                    if (touch_scroll_mode && resp.clicked()) || resp.changed() || indented || shortcut.text_changed {
                        self.mobile_ui.script_ime_suppressed = false;
                    }
                    // When scrolling with a second finger while Finger 1 is held down
                    // selecting, keep extending the selection primary cursor to Finger 1's
                    // position over the scrolled code (even if Finger 1 stayed stationary).
                    if two_finger_scroll != egui::Vec2::ZERO {
                        if let Some(sel_pos) = two_finger_select_pos {
                            let cursor_at_sel = out.galley.cursor_from_pos(sel_pos - out.galley_pos);
                            if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), editor_id) {
                                let next_cr = if let Some(mut cr) = st.cursor.char_range() {
                                    cr.primary = cursor_at_sel;
                                    cr
                                } else {
                                    egui::text::CCursorRange::one(cursor_at_sel)
                                };
                                st.cursor.set_char_range(Some(next_cr));
                                st.store(ui.ctx(), editor_id);
                                effective_cursor_range = Some(next_cr);
                            }
                            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                            script_had_focus = true;
                        }
                    }

                    // Touch long-press word select in scroll mode: holding stationary for
                    // 0.42s selects the word under the finger (and preserves that selection
                    // on finger lift) so Android/iOS users can highlight & copy without even
                    // switching to Text Select mode first.
                    let mut long_press_suppress_ime = false;
                    if touch_scroll_mode && buf.color_picker.is_none() && !buf.autocomplete.open {
                        let (primary_down, press_origin, cur_pos) = ui.input(|i| {
                            (
                                i.pointer.primary_down(),
                                i.pointer.press_origin(),
                                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                            )
                        });
                        let on_overlay = |p: egui::Pos2| {
                            buf.touch_clipboard_rect.is_some_and(|r| r.contains(p))
                                || buf.top_right_pill_rect.is_some_and(|r| r.contains(p))
                        };
                        let in_code = primary_down
                            && press_origin.is_some_and(|o| {
                                code_rect.contains(o)
                                    && !on_overlay(o)
                                    && ui.ctx().layer_id_at(o) == Some(ui.layer_id())
                            });
                        if in_code {
                            match buf.touch_long_press {
                                Some((started, origin, false)) => {
                                    if cur_pos.is_some_and(|p| p.distance(origin) > 10.0) {
                                        buf.touch_long_press = None;
                                    } else if started.elapsed().as_secs_f32() >= 0.42 {
                                        let ccursor = out.galley.cursor_from_pos(origin - out.galley_pos);
                                        let word_range = word_char_range_at(&buf.text, ccursor.index.0);
                                        if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), editor_id) {
                                            st.cursor.set_char_range(Some(word_range));
                                            st.store(ui.ctx(), editor_id);
                                        }
                                        effective_cursor_range = Some(word_range);
                                        buf.touch_long_press = Some((started, origin, true));
                                        buf.touch_long_press_range = Some(word_range);
                                        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                                        script_had_focus = true;
                                        long_press_suppress_ime = true;
                                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                                        ui.ctx().request_repaint();
                                    } else {
                                        ui.ctx().request_repaint_after(Duration::from_millis(40));
                                    }
                                }
                                Some((_, _, true)) => {
                                    if let Some(keep) = buf.touch_long_press_range {
                                        if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), editor_id) {
                                            st.cursor.set_char_range(Some(keep));
                                            st.store(ui.ctx(), editor_id);
                                        }
                                        effective_cursor_range = Some(keep);
                                    }
                                    long_press_suppress_ime = true;
                                }
                                None => {
                                    if let Some(origin) = press_origin {
                                        buf.touch_long_press = Some((Instant::now(), origin, false));
                                        ui.ctx().request_repaint_after(Duration::from_millis(45));
                                    }
                                }
                            }
                        } else {
                            buf.touch_long_press = None;
                            if let Some(keep) = buf.touch_long_press_range.take() {
                                // Restore the long-pressed word selection after `TextEdit`'s
                                // release `clicked()` collapses it back to a single caret.
                                if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), editor_id) {
                                    st.cursor.set_char_range(Some(keep));
                                    st.store(ui.ctx(), editor_id);
                                }
                                effective_cursor_range = Some(keep);
                                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                                script_had_focus = true;
                                long_press_suppress_ime = true;
                            }
                        }
                    } else {
                        buf.touch_long_press = None;
                        buf.touch_long_press_range = None;
                    }

                    // While touch Text Select mode, post-select IME suppression, or a
                    // touch long-press selection is active, suppress IME output so
                    // highlighting or keeping a selection never pops up the soft keyboard.
                    if (touch_editor && self.mobile_ui.script_touch_select)
                        || self.mobile_ui.script_ime_suppressed
                        || long_press_suppress_ime
                    {
                        ui.ctx().output_mut(|o| o.ime = None);
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                        });
                    }

                    if let Some(cr) = effective_cursor_range {
                        let lo = cr.primary.index.0.min(cr.secondary.index.0);
                        let hi = cr.primary.index.0.max(cr.secondary.index.0);
                        if lo < hi {
                            has_selection = true;
                            let p_lo = out
                                .galley
                                .pos_from_cursor(egui::text::CCursor::new(lo))
                                .translate(out.galley_pos.to_vec2());
                            let p_hi = out
                                .galley
                                .pos_from_cursor(egui::text::CCursor::new(hi))
                                .translate(out.galley_pos.to_vec2());
                            sel_bounds = Some(p_lo.union(p_hi));
                        }
                    }

                    // Desktop / mouse right-click context menu for Cut / Copy / Paste / Select All.
                    // On touch devices, suppress long-press context menus here because the script
                    // editor already handles touch long-press selection with its floating Copy/Cut/Paste bar.
                    if !touch_scroll_mode || !resp.flags.contains(egui::response::Flags::LONG_TOUCHED) {
                        resp.context_menu(|ui| {
                            ui.set_min_width(150.0);
                            let can_paste = can_paste_text_clipboard();
                            if ui.add_enabled(has_selection, egui::Button::new("Cut")).clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::Cut);
                                ui.close();
                            }
                            if ui.add_enabled(has_selection, egui::Button::new("Copy")).clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::Copy);
                                ui.close();
                            }
                            if ui.add_enabled(can_paste, egui::Button::new("Paste")).clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::Paste);
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Select All").clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::SelectAll);
                                ui.close();
                            }
                            ui.separator();
                            if ui.add_enabled(local_can_undo, egui::Button::new("Undo")).clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::Undo);
                                ui.close();
                            }
                            if ui.add_enabled(local_can_redo, egui::Button::new("Redo")).clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::Redo);
                                ui.close();
                            }
                            ui.separator();
                            if ui.button("Format Document").clicked() {
                                pending_toolbar_action = Some(ScriptToolbarAction::FormatDocument);
                                ui.close();
                            }
                        });
                    }

                    // Paint subtle active-line tint + vertical indent guides aligned to exact galley metrics.
                    let guide_rect = egui::Rect::from_min_max(
                        out.galley_pos,
                        egui::pos2(resp.rect.max.x.max(code_rect.max.x), resp.rect.max.y),
                    );
                    let galley_row_h = out
                        .galley
                        .rows
                        .first()
                        .map(|r| r.rect().height())
                        .filter(|&h| h > 1.0)
                        .unwrap_or(row_h);
                    let (cur_caret_line, cur_caret_band_y) = if let Some(c) = out.cursor_range {
                        let at = out
                            .galley
                            .pos_from_cursor(c.primary)
                            .translate(out.galley_pos.to_vec2());
                        let line = crate::plugin_host::script_docs::pos_of(&buf.text, c.primary.index.0)
                            .0
                            .max(1) as usize;
                        (Some(line), Some((at.min.y, at.max.y)))
                    } else {
                        (Some(buf.last_cursor.0), None)
                    };
                    decor::paint_editor_guides(
                        ui.painter(),
                        out.galley_pos,
                        guide_rect,
                        &buf.text,
                        galley_row_h,
                        char_w,
                        file_indent.width,
                        cur_caret_line,
                        cur_caret_band_y,
                        &script_theme.decor,
                    );

                    // Paint Team Create remote collaborator selections, carets, and name pills.
                    if !remote_cursors.is_empty() {
                        let painter = ui.painter();
                        for (peer_name, rgb, spans) in &remote_cursors {
                            let peer_col = Color32::from_rgb(
                                (rgb[0].clamp(0.0, 1.0) * 255.0) as u8,
                                (rgb[1].clamp(0.0, 1.0) * 255.0) as u8,
                                (rgb[2].clamp(0.0, 1.0) * 255.0) as u8,
                            );
                            let sel_fill = Color32::from_rgba_unmultiplied(
                                peer_col.r(),
                                peer_col.g(),
                                peer_col.b(),
                                60,
                            );
                            for span in spans {
                                let a_idx = crate::plugin_host::script_docs::index_of(
                                    &buf.text,
                                    span.anchor_line.max(1) as i64,
                                    span.anchor_col.max(1) as i64,
                                );
                                let p_idx = crate::plugin_host::script_docs::index_of(
                                    &buf.text,
                                    span.pos_line.max(1) as i64,
                                    span.pos_col.max(1) as i64,
                                );
                                let (lo, hi) = (a_idx.min(p_idx), a_idx.max(p_idx));
                                if lo < hi {
                                    let p_lo = out
                                        .galley
                                        .pos_from_cursor(egui::text::CCursor::new(lo))
                                        .translate(out.galley_pos.to_vec2());
                                    let p_hi = out
                                        .galley
                                        .pos_from_cursor(egui::text::CCursor::new(hi))
                                        .translate(out.galley_pos.to_vec2());
                                    if (p_lo.min.y - p_hi.min.y).abs() < row_h * 0.5 {
                                        let r_sel = egui::Rect::from_min_max(
                                            egui::pos2(p_lo.min.x, p_lo.min.y),
                                            egui::pos2(p_hi.max.x.max(p_lo.min.x + 2.0), p_hi.max.y),
                                        );
                                        painter.rect_filled(r_sel, 2.0, sel_fill);
                                    } else {
                                        let r_first = egui::Rect::from_min_max(
                                            p_lo.min,
                                            egui::pos2(guide_rect.max.x, p_lo.max.y),
                                        );
                                        painter.rect_filled(r_first, 1.0, sel_fill);
                                        if p_hi.min.y > p_lo.max.y + 1.0 {
                                            let r_mid = egui::Rect::from_min_max(
                                                egui::pos2(out.galley_pos.x, p_lo.max.y),
                                                egui::pos2(guide_rect.max.x, p_hi.min.y),
                                            );
                                            painter.rect_filled(r_mid, 0.0, sel_fill);
                                        }
                                        let r_last = egui::Rect::from_min_max(
                                            egui::pos2(out.galley_pos.x, p_hi.min.y),
                                            egui::pos2(p_hi.max.x, p_hi.max.y),
                                        );
                                        painter.rect_filled(r_last, 1.0, sel_fill);
                                    }
                                }
                                let caret = out
                                    .galley
                                    .pos_from_cursor(egui::text::CCursor::new(p_idx))
                                    .translate(out.galley_pos.to_vec2());
                                let bar = egui::Rect::from_min_size(
                                    caret.min,
                                    egui::vec2(2.0, caret.height().max(row_h)),
                                );
                                painter.rect_filled(bar, 1.0, peer_col);
                                // Compact collaborator name tag above the caret
                                let tag_galley = painter.layout_no_wrap(
                                    peer_name.clone(),
                                    FontId::proportional(10.0),
                                    Color32::WHITE,
                                );
                                let tag_sz = tag_galley.size() + egui::vec2(8.0, 2.0);
                                let tag_y = (bar.min.y - tag_sz.y).max(code_rect.min.y + 2.0);
                                let tag_rect = egui::Rect::from_min_size(
                                    egui::pos2(bar.min.x, tag_y),
                                    tag_sz,
                                );
                                painter.rect_filled(tag_rect, 3.0, peer_col);
                                painter.galley(
                                    tag_rect.min + egui::vec2(4.0, 1.0),
                                    tag_galley,
                                    Color32::WHITE,
                                );
                            }
                        }
                    }

                    // Inline clickable Color3 swatches aligned directly inside each call's galley slot.
                    if buf.text.len() > LARGE_SCRIPT_HIGHLIGHT_BYTES {
                        buf.color_swatches.clear();
                        buf.color_swatches_for = None;
                    } else if buf.color_swatches_for.as_deref() != Some(buf.text.as_str()) {
                        buf.color_swatches = color_swatches::find_swatches(&buf.text);
                        buf.color_swatches_for = Some(buf.text.clone());
                    }
                    let active_swatch_range = buf.color_picker.as_ref().map(|p| &p.range);
                    let swatch_hit = color_swatches::paint_and_interact_swatches(
                        ui,
                        &out.galley,
                        out.galley_pos,
                        &buf.text,
                        &buf.color_swatches,
                        galley_row_h,
                        swatch_size,
                        bg,
                        active_swatch_range,
                        editor_id,
                    );
                    if swatch_hit.clicked.is_some() {
                        clicked_color_swatch = swatch_hit.clicked;
                    }

                    // Paint addon inline end-of-line ghost decorations (`rustudio.editor.on_change`).
                    if !buf.addon_decorations.is_empty() {
                        let painter = ui.painter();
                        let ghost_font = FontId::monospace((font.size - 1.0).max(9.5));
                        for dec in &buf.addon_decorations {
                            let Some(txt) = dec.text.as_deref() else { continue };
                            let row_idx = dec.line.saturating_sub(1);
                            if let Some(row) = out.galley.rows.get(row_idx) {
                                let r = row.rect().translate(out.galley_pos.to_vec2());
                                let col = dec
                                    .color
                                    .unwrap_or_else(|| theme::text_dim().gamma_multiply(0.75));
                                painter.text(
                                    egui::pos2(r.max.x + 14.0, r.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    txt,
                                    ghost_font.clone(),
                                    col,
                                );
                            }
                        }
                    }

                    // Paint Block or Underline cursor overlay when requested by a modal addon (e.g. Vim).
                    if (focused || resp.has_focus())
                        && addon_cursor_style != crate::addons::host::EditorCursorStyle::Line
                    {
                        if let Some(c) = out.cursor_range {
                            let at = out
                                .galley
                                .pos_from_cursor(c.primary)
                                .translate(out.galley_pos.to_vec2());
                            let h = at.height().max(galley_row_h);
                            let w = char_w.max(7.0);
                            let col = theme::select();
                            match addon_cursor_style {
                                crate::addons::host::EditorCursorStyle::Block => {
                                    let block = egui::Rect::from_min_size(at.min, egui::vec2(w, h));
                                    ui.painter().rect_filled(
                                        block,
                                        1.5,
                                        col.gamma_multiply(0.38),
                                    );
                                    ui.painter().rect_stroke(
                                        block,
                                        1.5,
                                        Stroke::new(1.2, col),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                crate::addons::host::EditorCursorStyle::Underline => {
                                    let bar = egui::Rect::from_min_size(
                                        egui::pos2(at.min.x, at.min.y + h - 2.5),
                                        egui::vec2(w, 2.5),
                                    );
                                    ui.painter().rect_filled(bar, 1.0, col);
                                }
                                crate::addons::host::EditorCursorStyle::Line => {}
                            }
                        }
                    }

                    // Hover card (type + docs + diagnostics) and Ctrl+Click Go-to-Definition!
                    if resp.hovered() && !swatch_hit.hovered_any && buf.color_picker.is_none() {
                        if let Some(pos) = ui.ctx().pointer_hover_pos() {
                            let ccursor = out.galley.cursor_from_pos(pos - out.galley_pos);
                            let byte_idx = buf
                                .text
                                .char_indices()
                                .nth(ccursor.index.0)
                                .map_or(buf.text.len(), |(idx, _)| idx);
                            let hover = buf.analysis.hover_at(byte_idx).cloned();
                            let starts = line_starts(&buf.text);
                            let hit_diags: Vec<runtime::ScriptDiag> = all_diags
                                .iter()
                                .filter(|d| {
                                    diag_span(&buf.text, &starts, d)
                                        .is_some_and(|sp| byte_idx >= sp.start && byte_idx <= sp.end)
                                })
                                .cloned()
                                .collect();
                            let ctrl_held = ui.input(|i| i.modifiers.command || i.modifiers.ctrl);
                            if ctrl_held && hover.as_ref().is_some_and(|h| h.goto.is_some()) {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                if ui.input(|i| i.pointer.primary_clicked()) {
                                    jump_target = hover.as_ref().and_then(|h| h.goto.clone());
                                }
                            } else if !buf.autocomplete.open && (hover.is_some() || !hit_diags.is_empty()) {
                                hover_card_data = Some((pos, hover, hit_diags));
                            } else if !buf.autocomplete.open && has_addon_hover_handlers {
                                let (ln, col) = crate::plugin_host::script_docs::pos_of(
                                    &buf.text,
                                    ccursor.index.0,
                                );
                                let word = word_at_byte(&buf.text, byte_idx);
                                addon_hover_query = Some((
                                    pos,
                                    byte_idx,
                                    ln.max(1) as usize,
                                    col.max(1) as usize,
                                    word,
                                ));
                            }
                        }
                    }

                    let viewport_resized = (focused || resp.has_focus())
                        && buf.last_code_height > 0.0
                        && (code_rect.height() - buf.last_code_height).abs() > 20.0;
                    if let Some(c) = out.cursor_range {
                        let at = out.galley.pos_from_cursor(c.primary).translate(out.galley_pos.to_vec2());
                        caret_rect = Some(at);
                        galley_pos = Some(out.galley_pos);
                        let keep_caret_visible = resp.changed()
                            || (resp.gained_focus()
                                && !self.mobile_ui.script_touch_select
                                && !self.mobile_ui.script_ime_suppressed)
                            || indented
                            || shortcut.text_changed
                            || addon_key_changed
                            || addon_key_moved_cursor
                            || ac_action == autocomplete::KeyAction::Accepted
                            || ca_action == code_assist::KeyAction::Accepted
                            || viewport_resized;
                        if keep_caret_visible {
                            let pad = egui::vec2(28.0, row_h * 0.75);
                            let align = if viewport_resized {
                                Some(egui::Align::Center)
                            } else {
                                None
                            };
                            ui.scroll_to_rect(at.expand2(pad), align);
                        }
                    }
                    buf.last_code_height = code_rect.height();
                    if resp.changed() {
                        changed = true;
                        buf.edited = Instant::now();
                        if let (Some(before), Some(sess)) =
                            (pre_edit_text.as_deref(), buf.active_snippet.as_mut())
                        {
                            if !sess.sync_with_text_edit(before, &buf.text) {
                                buf.active_snippet = None;
                            }
                        }
                    }
                });
            });
        buf.last_scroll_y = scroll_out.state.offset.y;
        buf.last_content_size = scroll_out.content_size;
        (
            scroll_out.content_size.y.max(total_lines as f32 * row_h),
            scroll_out.inner_rect.height().max(code_rect.height()).max(1.0),
        )
        };

        // Overview minimap / diagnostic scrollbar strip on right edge
        let search_lines: Vec<usize> = if search_matches.is_empty() {
            Vec::new()
        } else {
            let starts = line_starts(&buf.text);
            search_matches
                .iter()
                .map(|m| match starts.binary_search(&m.start) {
                    Ok(i) => i + 1,
                    Err(i) => i.max(1),
                })
                .collect()
        };
        let mut dom_scroll_top_line: Option<f32> = None;
        if let Some(target_y) = decor::paint_overview_ruler(
            ui,
            ruler_rect,
            total_lines,
            &all_diags,
            &search_lines,
            &buf.diff_lines,
            Some(buf.last_cursor.0),
            buf.last_scroll_y,
            content_h,
            viewport_h,
            &script_theme.decor,
        ) {
            if web_dom_mode {
                dom_scroll_top_line = Some(target_y / row_h.max(1.0));
                buf.pending_scroll_y = None;
            } else {
                buf.pending_scroll_y = Some(target_y);
            }
            buf.last_scroll_y = target_y;
            ui.ctx().request_repaint();
        } else if web_dom_active {
            if let Some(target_y) = buf.pending_scroll_y.take() {
                dom_scroll_top_line = Some(target_y / row_h.max(1.0));
                buf.last_scroll_y = target_y;
            }
        }

        // Floating Sticky Scroll overlay pinned to the top edge of code_rect (ZERO layout shift!).
        // Hide on compact mobile typing viewports so it never covers the few visible code lines.
        let top_vis_line = ((buf.last_scroll_y / row_h).floor().max(0.0) as usize) + 1;
        let sticky_fn = if web_dom_mode || (compact_mobile && code_rect.height() < 120.0) {
            None
        } else {
            buf.fn_spans
                .iter()
                .rev()
                .find(|f| top_vis_line > f.start_line && top_vis_line <= f.end_line)
                .cloned()
        };
        if let Some(sf) = sticky_fn {
            let sticky_w = (code_rect.width() - 180.0).clamp(120.0, (code_rect.width() - 24.0).max(120.0));
            let sticky_rect = egui::Rect::from_min_size(code_rect.min, egui::vec2(sticky_w, 22.0));
            let sticky_resp = ui.interact(
                sticky_rect,
                egui::Id::new(("script_sticky_overlay", r)),
                egui::Sense::click(),
            );
            let sticky_bg = if sticky_resp.hovered() {
                theme::hover_bg()
            } else {
                Color32::from_rgba_unmultiplied(
                    bg.r().saturating_add(10),
                    bg.g().saturating_add(10),
                    bg.b().saturating_add(14),
                    238,
                )
            };
            ui.painter().rect_filled(sticky_rect, 0.0, sticky_bg);
            ui.painter().line_segment(
                [sticky_rect.left_bottom(), sticky_rect.right_bottom()],
                Stroke::new(1.0, theme::divider()),
            );
            ui.painter().line_segment(
                [sticky_rect.right_top(), sticky_rect.right_bottom()],
                Stroke::new(1.0, theme::divider()),
            );
            ui.painter().with_clip_rect(sticky_rect.shrink2(egui::vec2(8.0, 0.0))).text(
                egui::pos2(sticky_rect.min.x + 10.0, sticky_rect.center().y),
                egui::Align2::LEFT_CENTER,
                format!("{:>4}  {}", sf.start_line, sf.header),
                FontId::monospace(11.5),
                theme::text_dim(),
            );
            if sticky_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if sticky_resp.on_hover_text("Click to jump to function definition").clicked() {
                goto = Some(sf.start_line);
                buf.pending_scroll_y = Some(center_y_for(sf.start_line));
                ui.ctx().request_repaint();
            }
        }

        // Floating Top-Right Overlay Pill (diagnostic counts + search + global find + touch select toggle)
        // Hide while typing in a tiny landscape mobile viewport so code stays completely unobstructed.
        buf.top_right_pill_rect = None;
        if !web_dom_mode && !(compact_mobile && code_rect.height() < 120.0) {
        let overlay_anchor = egui::pos2((code_rect.max.x - 18.0).max(code_rect.min.x + 80.0), code_rect.min.y + 8.0);
        let pill_out = egui::Area::new(egui::Id::new(("script_top_right_overlay", r)))
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_TOP)
            .fixed_pos(overlay_anchor)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(
                        theme::panel().r(),
                        theme::panel().g(),
                        theme::panel().b(),
                        236,
                    ))
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(6.0)
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 3],
                        blur: 10,
                        spread: 0,
                        color: Color32::from_black_alpha(95),
                    })
                    .inner_margin(egui::Margin::symmetric(6, 3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            if error_count == 0 && warning_count == 0 {
                                let ok_color = Color32::from_rgb(110, 200, 130);
                                ui.label(rustudio_engine::ti::text("check", 12.0).color(ok_color));
                                ui.label(RichText::new("0").size(11.5).color(ok_color));
                            } else {
                                if error_count > 0 {
                                    let btn = egui::Button::new(
                                        RichText::new(format!("✖ {error_count}")).size(11.5).color(theme::error()),
                                    )
                                    .fill(if buf.show_diags { theme::active_tab() } else { Color32::TRANSPARENT })
                                    .stroke(if buf.show_diags {
                                        Stroke::new(1.0, theme::divider())
                                    } else {
                                        Stroke::NONE
                                    })
                                    .corner_radius(4.0);
                                    if ui.add(btn).on_hover_text("Toggle Problems panel").clicked() {
                                        buf.show_diags = !buf.show_diags;
                                    }
                                }
                                if warning_count > 0 {
                                    let btn = egui::Button::new(
                                        RichText::new(format!("⚠ {warning_count}")).size(11.5).color(theme::warn()),
                                    )
                                    .fill(if buf.show_diags { theme::active_tab() } else { Color32::TRANSPARENT })
                                    .stroke(if buf.show_diags {
                                        Stroke::new(1.0, theme::divider())
                                    } else {
                                        Stroke::NONE
                                    })
                                    .corner_radius(4.0);
                                    if ui.add(btn).on_hover_text("Toggle Problems panel").clicked() {
                                        buf.show_diags = !buf.show_diags;
                                    }
                                }
                            }

                            // Subtle vertical hairline between diagnostics and search icons
                            let (sep_rect, _) = ui.allocate_exact_size(egui::vec2(5.0, 14.0), egui::Sense::hover());
                            ui.painter().line_segment(
                                [
                                    egui::pos2(sep_rect.center().x, sep_rect.min.y),
                                    egui::pos2(sep_rect.center().x, sep_rect.max.y),
                                ],
                                Stroke::new(1.0, theme::divider()),
                            );

                            if desktop_touch_chrome {
                                let sel_tip = if self.mobile_ui.script_touch_select {
                                    "Text Select Mode (On — drag to highlight, 2nd finger scrolls)"
                                } else {
                                    "Text Select Mode (Off — tap to drag-select text)"
                                };
                                if decor::crisp_icon_btn(ui, "cursor-text", self.mobile_ui.script_touch_select, sel_tip) {
                                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                                    let was_select = self.mobile_ui.script_touch_select;
                                    self.mobile_ui.script_touch_select = !self.mobile_ui.script_touch_select;
                                    if self.mobile_ui.script_touch_select {
                                        self.mobile_ui.script_ime_suppressed = false;
                                        crate::android_bridge::hide_keyboard_now();
                                        ui.ctx().output_mut(|o| o.ime = None);
                                        ui.ctx().data_mut(|d| {
                                            d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                                        });
                                    } else if was_select && !crate::android_bridge::is_ime_visible() {
                                        self.mobile_ui.script_ime_suppressed = true;
                                        ui.ctx().output_mut(|o| o.ime = None);
                                        ui.ctx().data_mut(|d| {
                                            d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                                        });
                                    }
                                    ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                                    script_had_focus = true;
                                    ui.ctx().request_repaint();
                                }
                            }

                            let find_tip = if touch_editor { "Find & Replace" } else { "Find & Replace (Ctrl+F / Ctrl+H)" };
                            if decor::crisp_icon_btn(ui, "search", buf.find.open, find_tip) {
                                buf.find.open = !buf.find.open;
                                if buf.find.open {
                                    buf.find.focus_query = true;
                                }
                            }
                            let gfind_tip = if touch_editor { "Find in All Scripts" } else { "Find in All Scripts (Ctrl+Shift+F)" };
                            if decor::crisp_icon_btn(ui, "file-search", false, gfind_tip) {
                                open_global_find = true;
                            }
                        });
                    });
            });
        buf.top_right_pill_rect = Some(pill_out.response.rect);
        }

        // Floating Touch Selection & Clipboard Bar in Desktop UI on touch devices
        // (tablets / desktop-mode phones don't have the Mobile Drawer script toolbar).
        buf.touch_clipboard_rect = None;
        let show_touch_clipboard = !web_dom_mode
            && desktop_touch_chrome
            && !show_desktop_touch_bar
            && (has_selection || self.mobile_ui.script_touch_select)
            && buf.color_picker.is_none()
            && !buf.autocomplete.open
            && code_rect.height() >= 72.0;
        if show_touch_clipboard {
            let (bar_pos, bar_pivot) = if let Some(sb) = sel_bounds {
                let cx = sb.center().x.clamp(code_rect.min.x + 110.0, (code_rect.max.x - 110.0).max(code_rect.min.x + 110.0));
                if sb.min.y - 38.0 >= code_rect.min.y + 34.0 {
                    (egui::pos2(cx, (sb.min.y - 8.0).min(code_rect.max.y - 10.0)), egui::Align2::CENTER_BOTTOM)
                } else {
                    (egui::pos2(cx, (sb.max.y + 8.0).clamp(code_rect.min.y + 38.0, code_rect.max.y - 38.0)), egui::Align2::CENTER_TOP)
                }
            } else {
                (egui::pos2(code_rect.center().x, code_rect.max.y - 10.0), egui::Align2::CENTER_BOTTOM)
            };
            let bar_out = egui::Area::new(egui::Id::new(("script_touch_clipboard_bar", r)))
                .order(egui::Order::Foreground)
                .pivot(bar_pivot)
                .fixed_pos(bar_pos)
                .show(ui.ctx(), |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(
                            theme::panel().r(),
                            theme::panel().g(),
                            theme::panel().b(),
                            244,
                        ))
                        .stroke(Stroke::new(1.0, theme::divider()))
                        .corner_radius(8.0)
                        .shadow(egui::epaint::Shadow {
                            offset: [0, 4],
                            blur: 14,
                            spread: 0,
                            color: Color32::from_black_alpha(120),
                        })
                        .inner_margin(egui::Margin::symmetric(6, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let mut pill_btn = |ui: &mut egui::Ui, label: &str, primary: bool| -> bool {
                                    let fill = if primary {
                                        theme::accent()
                                    } else {
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 18)
                                    };
                                    let fg = if primary { Color32::WHITE } else { theme::text() };
                                    let resp = ui.add(
                                        egui::Button::new(RichText::new(label).size(12.0).color(fg).strong())
                                            .fill(fill)
                                            .corner_radius(5.0)
                                            .min_size(egui::vec2(0.0, 24.0)),
                                    );
                                    if resp.is_pointer_button_down_on() || resp.clicked() {
                                        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                                        script_had_focus = true;
                                    }
                                    resp.clicked()
                                };
                                if has_selection {
                                    if pill_btn(ui, "Copy", true) {
                                        pending_toolbar_action = Some(ScriptToolbarAction::Copy);
                                    }
                                    if pill_btn(ui, "Cut", false) {
                                        pending_toolbar_action = Some(ScriptToolbarAction::Cut);
                                    }
                                }
                                if pill_btn(ui, "Paste", false) {
                                    pending_toolbar_action = Some(ScriptToolbarAction::Paste);
                                }
                                if pill_btn(ui, "All", false) {
                                    pending_toolbar_action = Some(ScriptToolbarAction::SelectAll);
                                }
                                if self.mobile_ui.script_touch_select {
                                    if pill_btn(ui, "Done", false) {
                                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                                        self.mobile_ui.script_touch_select = false;
                                        if !crate::android_bridge::is_ime_visible() {
                                            self.mobile_ui.script_ime_suppressed = true;
                                            ui.ctx().output_mut(|o| o.ime = None);
                                            ui.ctx().data_mut(|d| {
                                                d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                                            });
                                        }
                                        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                                        script_had_focus = true;
                                        ui.ctx().request_repaint();
                                    }
                                }
                            });
                        });
                });
            buf.touch_clipboard_rect = Some(bar_out.response.rect);
        }

        // Collapsible Bottom Problems Drawer (above status footer — never shifts the top of code!)
        if problems_rect.height() >= 32.0 && buf.show_diags && !all_diags.is_empty() {
            ui.painter().rect_filled(problems_rect, 0.0, theme::panel());
            ui.painter().line_segment(
                [problems_rect.left_top(), problems_rect.right_top()],
                Stroke::new(1.0, theme::divider()),
            );
            let mut prob_ui = ui.new_child(
                egui::UiBuilder::new().max_rect(problems_rect.shrink2(egui::vec2(8.0, 4.0))),
            );
            prob_ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("Problems ({})", all_diags.len()))
                        .size(11.5)
                        .strong()
                        .color(theme::text_dim()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if decor::crisp_icon_btn(ui, "x", false, "Close Problems") {
                        buf.show_diags = false;
                    }
                });
            });
            egui::ScrollArea::vertical()
                .id_salt(("script_diags", r))
                .auto_shrink([false, false])
                .show(&mut prob_ui, |ui| {
                    for d in &all_diags {
                        let (glyph, color) = match d.severity {
                            runtime::DiagSeverity::Error => ("✖", theme::error()),
                            runtime::DiagSeverity::Warning => ("⚠", theme::warn()),
                        };
                        let row_w = ui.available_width();
                        let (rr, resp) = ui.allocate_exact_size(egui::vec2(row_w, 20.0), egui::Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(rr, 4.0, theme::hover_bg());
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        ui.painter().text(
                            egui::pos2(rr.min.x + 6.0, rr.center().y),
                            egui::Align2::LEFT_CENTER,
                            glyph,
                            FontId::proportional(11.5),
                            color,
                        );
                        ui.painter().text(
                            egui::pos2(rr.min.x + 22.0, rr.center().y),
                            egui::Align2::LEFT_CENTER,
                            format!("Ln {:>4}", d.line),
                            FontId::monospace(11.0),
                            theme::text_dim(),
                        );
                        ui.painter().text(
                            egui::pos2(rr.min.x + 84.0, rr.center().y),
                            egui::Align2::LEFT_CENTER,
                            &d.message,
                            FontId::proportional(11.5),
                            theme::text(),
                        );
                        if resp.clicked() {
                            goto = Some(d.line);
                            buf.pending_scroll_y = Some(center_y_for(d.line));
                            ui.ctx().request_repaint();
                        }
                    }
                });
        }

        // Sleek bottom status footer (`Ln X, Col Y` · `Outline` · `Tabs: 4` · `N lines` · `Luau`)
        if footer_rect.height() >= 16.0 {
            ui.painter().rect_filled(footer_rect, 0.0, theme::panel_dark());
            ui.painter().line_segment(
                [egui::pos2(footer_rect.min.x, footer_rect.min.y), egui::pos2(footer_rect.max.x, footer_rect.min.y)],
                Stroke::new(1.0, theme::divider()),
            );
            let mut footer_ui = ui.new_child(
                egui::UiBuilder::new().max_rect(footer_rect.shrink2(egui::vec2(10.0, 0.0))),
            );
            footer_ui.horizontal_centered(|ui| {
                // Phase 2B addon mode/status badge (e.g. Vim `-- NORMAL --` / `-- INSERT --`).
                if let Some(badge) = &addon_status_badge {
                    let tint = badge.color.unwrap_or_else(theme::select);
                    let badge_font = FontId::new(10.5, egui::FontFamily::Name("bold".into()));
                    let tw = ui.fonts_mut(|f| {
                        f.layout_no_wrap(badge.text.clone(), badge_font.clone(), tint)
                            .size()
                            .x
                    });
                    let (br, _) = ui.allocate_exact_size(
                        egui::vec2(tw + 12.0, 15.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(br, 3.0, tint.gamma_multiply(0.20));
                    ui.painter().rect_stroke(
                        br,
                        3.0,
                        Stroke::new(0.8, tint.gamma_multiply(0.55)),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter()
                        .text(br.center(), egui::Align2::CENTER_CENTER, &badge.text, badge_font, tint);
                    ui.add_space(4.0);
                }
                let ln_btn = ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("Ln {}, Col {}", buf.last_cursor.0, buf.last_cursor.1))
                                .size(11.0)
                                .color(theme::text_dim()),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(3.0),
                    )
                    .on_hover_text(if mobile { "Go to Line" } else { "Go to Line (Ctrl+G)" });
                if ln_btn.clicked() {
                    buf.goto_line.open = true;
                    buf.goto_line.focus = true;
                    buf.goto_line.input.clear();
                }
                if !buf.fn_spans.is_empty() && footer_rect.width() >= 420.0 {
                    let cur_fn = buf
                        .fn_spans
                        .iter()
                        .rev()
                        .find(|f| buf.last_cursor.0 >= f.start_line && buf.last_cursor.0 <= f.end_line)
                        .map(|f| f.name.as_str())
                        .unwrap_or("Outline");
                    ui.label(RichText::new("·").size(11.0).color(theme::text_dim()));
                    egui::ComboBox::from_id_salt(("script_outline", r))
                        .selected_text(RichText::new(cur_fn).size(11.0).color(theme::text_dim()))
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for f in &buf.fn_spans {
                                let label = format!("{}  (Ln {})", f.name, f.start_line);
                                if ui.selectable_label(false, RichText::new(label).size(11.5)).clicked() {
                                    goto = Some(f.start_line);
                                    buf.pending_scroll_y = Some(center_y_for(f.start_line));
                                    ui.ctx().request_repaint();
                                }
                            }
                        });
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  {} lines  ·  Luau",
                            file_indent.status_label(),
                            total_lines
                        ))
                        .size(11.0)
                        .color(theme::text_dim()),
                    );
                    if ca_cfg.enabled && footer_rect.width() >= 360.0 {
                        ui.label(RichText::new("·").size(11.0).color(theme::text_dim()));
                        let (ca_label, ca_color) = if buf.code_assist.in_flight.is_some() {
                            ("Code Assist…".to_string(), theme::select())
                        } else if buf.code_assist.has_ghost_text() {
                            ("Code Assist (Tab)".to_string(), theme::select())
                        } else if let Some((msg, at)) = &buf.code_assist.last_status_msg {
                            if at.elapsed() < Duration::from_secs(4) {
                                (format!("Code Assist: {msg}"), theme::text_dim())
                            } else {
                                ("Code Assist".to_string(), theme::text_dim())
                            }
                        } else if ca_signed_in {
                            ("Code Assist".to_string(), theme::text_dim())
                        } else {
                            ("Code Assist (Sign in)".to_string(), theme::text_dim().gamma_multiply(0.65))
                        };
                        let hover = if ca_signed_in {
                            "Roblox Code Assist — click or press Alt+\\ to request an inline suggestion (Tab to accept)"
                        } else {
                            "Sign in to Roblox to enable Code Assist inline suggestions"
                        };
                        let ca_btn = ui
                            .add(
                                egui::Button::new(RichText::new(ca_label).size(11.0).color(ca_color))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(3.0),
                            )
                            .on_hover_text(hover);
                        if ca_btn.clicked() && ca_signed_in {
                            ca_footer_trigger = true;
                        }
                    }
                });
            });
        }

        // Floating Find & Replace bar (right-aligned directly underneath the top-right overlay pill)
        if buf.find.open {
            let bar_pos = egui::pos2((code_rect.max.x - 18.0).max(code_rect.min.x + 80.0), code_rect.min.y + 42.0);
            egui::Area::new(egui::Id::new(("script_find_area", r)))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_TOP)
                .fixed_pos(bar_pos)
                .show(ui.ctx(), |ui| {
                    match decor::draw_find_bar(ui, &mut buf.find, &search_matches, editor_id) {
                        decor::FindAction::Jump(rng) => jump_range = Some(rng),
                        decor::FindAction::ReplaceCurrent => {
                            if let Some(mi) = active_match {
                                if let Some(rng) = search_matches.get(mi).cloned() {
                                    buf.text.replace_range(rng.clone(), &buf.find.replace_with);
                                    let end = rng.start + buf.find.replace_with.len();
                                    jump_range = Some(end..end);
                                    changed = true;
                                    buf.edited = Instant::now();
                                }
                            }
                        }
                        decor::FindAction::ReplaceAll => {
                            if !search_matches.is_empty() {
                                for rng in search_matches.iter().rev() {
                                    buf.text.replace_range(rng.clone(), &buf.find.replace_with);
                                }
                                buf.find.current = 0;
                                changed = true;
                                buf.edited = Instant::now();
                            }
                        }
                        decor::FindAction::None => {}
                    }
                });
        }

        // Floating Go-to-Line pill (`Ctrl+G`)
        if buf.goto_line.open {
            let pos = egui::pos2((code_rect.center().x - 110.0).max(code_rect.min.x + 8.0), code_rect.min.y + 8.0);
            egui::Area::new(egui::Id::new(("script_goto_area", r)))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    if let Some(ln) = decor::draw_goto_line_bar(ui, &mut buf.goto_line, total_lines, editor_id) {
                        goto = Some(ln);
                        buf.pending_scroll_y = Some(center_y_for(ln));
                        ui.ctx().request_repaint();
                    }
                });
        }

        // Open or toggle the inline Color3 picker popup when a swatch is clicked.
        if let Some((idx, anchor)) = clicked_color_swatch {
            if let Some(sw) = buf.color_swatches.get(idx).cloned() {
                let toggling_same = buf
                    .color_picker
                    .as_ref()
                    .is_some_and(|p| p.range == sw.range);
                if let Some(prev) = buf.color_picker.take() {
                    finalize_color_picker_undo(ui.ctx(), editor_id, &buf.text, &prev);
                }
                if !toggling_same {
                    buf.autocomplete.dismiss();
                    buf.color_picker = Some(color_swatches::ColorPickerPopup::open(
                        &sw,
                        &buf.text,
                        anchor,
                        frame_nr,
                    ));
                }
                ui.ctx().request_repaint();
            }
        }

        // Floating Color3 picker popup anchored to the clicked swatch.
        let mut color_picker_changed = false;
        if let Some(mut picker) = buf.color_picker.take() {
            let valid_span = buf
                .text
                .get(picker.range.clone())
                .is_some_and(|s| s == picker.last_literal);
            if valid_span {
                match color_swatches::draw_color_picker_popup(
                    ui.ctx(),
                    &mut picker,
                    editor_id,
                    frame_nr,
                ) {
                    color_swatches::PickerEvent::None => {
                        buf.color_picker = Some(picker);
                    }
                    color_swatches::PickerEvent::Changed(new_literal) => {
                        if apply_color_picker_edit(
                            ui.ctx(),
                            editor_id,
                            &mut buf.text,
                            &mut picker,
                            &new_literal,
                        ) {
                            changed = true;
                            color_picker_changed = true;
                            buf.edited = Instant::now();
                            buf.active_snippet = None;
                            buf.color_swatches = color_swatches::find_swatches(&buf.text);
                            buf.color_swatches_for = Some(buf.text.clone());
                            ui.ctx().request_repaint();
                        }
                        buf.color_picker = Some(picker);
                    }
                    color_swatches::PickerEvent::Close { restore_focus } => {
                        finalize_color_picker_undo(ui.ctx(), editor_id, &buf.text, &picker);
                        if restore_focus {
                            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                        }
                        ui.ctx().request_repaint();
                    }
                }
            } else {
                finalize_color_picker_undo(ui.ctx(), editor_id, &buf.text, &picker);
            }
        }

        // Paint unified hover card (type + docs + diagnostics)
        if let Some((pos, hover, diags)) = &hover_card_data {
            let refs: Vec<&runtime::ScriptDiag> = diags.iter().collect();
            decor::paint_hover_card(ui.ctx(), *pos, hover.as_ref(), &refs);
        }

        // Cursor / selection sync & F12 Go-to-Definition
        let mut state = egui::TextEdit::load_state(ui.ctx(), editor_id);
        let mut word_end: Option<usize> = None;
        let mut cursor_byte: Option<usize> = None;
        let mut live_cursor_span: Option<(usize, usize, usize, usize)> = None;
        if let Some(st) = state.as_mut() {
            if let Some(cr) = st.cursor.char_range() {
                let (a, b) = (cr.primary.index.0, cr.secondary.index.0);
                let pa = crate::plugin_host::script_docs::pos_of(&buf.text, a);
                let pb = crate::plugin_host::script_docs::pos_of(&buf.text, b);
                buf.last_cursor = (pa.0.max(1) as usize, pa.1.max(1) as usize);
                live_cursor_span = Some((
                    pb.0.max(1) as usize,
                    pb.1.max(1) as usize,
                    pa.0.max(1) as usize,
                    pa.1.max(1) as usize,
                ));
                crate::plugin_host::script_docs::set_selection(r, (pa.0, pa.1, pb.0, pb.1), true);
                if a == b {
                    word_end = Some(a);
                    cursor_byte = Some(buf.text.char_indices().nth(a).map_or(buf.text.len(), |(i, _)| i));
                }
            }
        }
        if f12_goto {
            if let Some(cb) = cursor_byte {
                jump_target = buf.analysis.goto_at(cb);
            }
        }

        // Paint floating Signature Help pill above caret when inside a call (and autocomplete isn't open).
        // Skip on tiny compact mobile typing viewports so it never covers the visible code lines.
        if focused && !buf.autocomplete.open && !(compact_mobile && code_rect.height() < 120.0) {
            if let (Some(cb), Some(cr)) = (cursor_byte, caret_rect) {
                let text_len = buf.text.len();
                let text_hash = hash_str_u64(&buf.text);
                let syms_len = buf.analysis.symbols.len();
                let sig = match buf.cached_sig_help.as_ref() {
                    Some((l, h, c, s, cached))
                        if *l == text_len && *h == text_hash && *c == cb && *s == syms_len =>
                    {
                        cached.clone()
                    }
                    _ => {
                        let computed = analysis::signature_help_at(&buf.text, cb, &buf.analysis);
                        buf.cached_sig_help =
                            Some((text_len, text_hash, cb, syms_len, computed.clone()));
                        computed
                    }
                };
                if let Some(sig) = sig {
                    let mut sig_cr = cr;
                    if ime_h > 0.0 && sig_cr.min.y > ime_visible_bottom - 4.0 {
                        let h = sig_cr.height();
                        sig_cr.min.y = (ime_visible_bottom - 4.0).max(screen_rect.top() + 34.0);
                        sig_cr.max.y = sig_cr.min.y + h;
                    }
                    decor::paint_signature_popup(ui.ctx(), sig_cr, &sig);
                }
            }
        }

        if let Some(rng) = jump_range {
            if let Some(mut st) = state.clone() {
                let a = buf.text[..rng.start.min(buf.text.len())].chars().count();
                let b = buf.text[..rng.end.min(buf.text.len())].chars().count();
                st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(a),
                    egui::text::CCursor::new(b),
                )));
                st.store(ui.ctx(), editor_id);
                let ln = buf.text[..rng.start.min(buf.text.len())].bytes().filter(|&c| c == b'\n').count() + 1;
                buf.pending_scroll_y = Some(center_y_for(ln));
                ui.ctx().request_repaint();
            }
        }
        if let (Some(line), Some(mut st)) = (goto, state.clone()) {
            let at = crate::plugin_host::script_docs::index_of(&buf.text, line as i64, 1);
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
            st.store(ui.ctx(), editor_id);
            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            self.scripts.goto.remove(&r);
        }
        if let Some((sel, mut st)) = crate::plugin_host::script_docs::take_selection_request(r).zip(state) {
            let a = crate::plugin_host::script_docs::index_of(&buf.text, sel.0, sel.1);
            let b = crate::plugin_host::script_docs::index_of(&buf.text, sel.2, sel.3);
            st.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(b), egui::text::CCursor::new(a))));
            st.store(ui.ctx(), editor_id);
        }

        let clip_rect_for_focus = buf.touch_clipboard_rect;
        let top_pill_rect_for_focus = buf.top_right_pill_rect;
        let ca_tooltip_rect_for_focus = buf.code_assist.tooltip_rect;
        let manual_trigger = ac_action == autocomplete::KeyAction::ManualTrigger;

        // Track active script editor for `Edit` menu routing & preserve focus when
        // interacting with the floating touch clipboard bar or top-right overlay pill.
        self.scripts.last_drawn = Some((r, frame_nr));
        if script_had_focus {
            self.scripts.last_focused = Some(r);
        }
        if desktop_touch_chrome && !web_dom_mode && (script_had_focus || self.scripts.last_focused == Some(r)) {
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new(SCRIPT_CUSTOM_ACCESSORY_FRAME_KEY), frame_nr);
            });
        }
        if let Some(bar_rect) = desktop_touch_bar_rect {
            let outcome = self.render_script_bottom_toolbar(ui, bar_rect, Some(r), true);
            if outcome.touched && !outcome.dismissed_keyboard {
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                self.scripts.last_focused = Some(r);
                if !self.mobile_ui.script_touch_select && !self.mobile_ui.script_ime_suppressed {
                    crate::android_bridge::keep_keyboard_alive();
                    let ime_r = caret_rect.unwrap_or(code_rect);
                    ui.ctx().output_mut(|o| {
                        if o.ime.is_none() {
                            o.ime = Some(egui::output::IMEOutput {
                                rect: ime_r,
                                cursor_rect: ime_r,
                                should_interrupt_composition: false,
                                purpose: egui::IMEPurpose::Normal,
                            });
                        }
                    });
                } else {
                    ui.ctx().output_mut(|o| o.ime = None);
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                    });
                }
                ui.ctx().request_repaint();
            }
        }
        if !ui.ctx().memory(|m| m.has_focus(editor_id)) {
            let ptr_in_script_overlay = ui.ctx().input(|i| {
                i.pointer.interact_pos().is_some_and(|p| {
                    clip_rect_for_focus.is_some_and(|cr| cr.contains(p))
                        || top_pill_rect_for_focus.is_some_and(|pr| pr.contains(p))
                        || ca_tooltip_rect_for_focus.is_some_and(|tr| tr.contains(p))
                })
            });
            if ptr_in_script_overlay {
                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                self.scripts.last_focused = Some(r);
                if self.mobile_ui.script_touch_select
                    || self.mobile_ui.script_ime_suppressed
                    || has_selection
                {
                    ui.ctx().output_mut(|o| o.ime = None);
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(egui::Id::new(SCRIPT_IME_SUPPRESSED_FRAME_KEY), frame_nr);
                    });
                }
            }
        }

        if let Some(act) = pending_toolbar_action {
            match act {
                ScriptToolbarAction::Copy => {
                    self.exec_script_edit_action(ui.ctx(), r, "copy");
                }
                ScriptToolbarAction::Cut => {
                    self.exec_script_edit_action(ui.ctx(), r, "cut");
                }
                ScriptToolbarAction::Paste => {
                    self.exec_script_edit_action(ui.ctx(), r, "paste");
                }
                ScriptToolbarAction::SelectAll => {
                    self.exec_script_edit_action(ui.ctx(), r, "select_all");
                }
                ScriptToolbarAction::Undo => {
                    self.exec_script_edit_action(ui.ctx(), r, "undo");
                }
                ScriptToolbarAction::Redo => {
                    self.exec_script_edit_action(ui.ctx(), r, "redo");
                }
                ScriptToolbarAction::FormatDocument => {
                    req_format_document = true;
                }
            }
            if touch_editor && (self.mobile_ui.script_touch_select || matches!(act, ScriptToolbarAction::Copy | ScriptToolbarAction::SelectAll)) {
                ui.ctx().output_mut(|o| o.ime = None);
            }
        }

        // Paint addon-provided hover card (`rustudio.editor.on_hover`) when no built-in hover matched.
        if hover_card_data.is_none() {
            if let Some((pos, byte_idx, ln, col, word)) = addon_hover_query {
                if let Some(txt) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) {
                    if let Some(ah) = self.ui.addon_host.collect_script_hover(
                        &script_id,
                        &txt,
                        byte_idx,
                        ln,
                        col,
                        &word,
                    ) {
                        let info = analysis::HoverInfo {
                            title: ah.title,
                            detail: ah.detail,
                            goto: None,
                        };
                        decor::paint_hover_card(ui.ctx(), pos, Some(&info), &[]);
                    }
                }
            }
        }

        // Phase 2B: `Shift+Alt+F` Format Document via highest-precedence enabled formatter addon.
        if req_format_document {
            if let Some(cur_text) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) {
                if let Some(formatted) = self.ui.addon_host.format_script(
                    &script_id,
                    &script_name,
                    &cur_text,
                    file_indent.spaces,
                    file_indent.width,
                ) {
                    if formatted != cur_text {
                        if let Some(b) = self.scripts.bufs.get_mut(&r) {
                            let (cb, ab) = load_cursor_bytes(ui.ctx(), editor_id, &b.text);
                            let mut st =
                                egui::TextEdit::load_state(ui.ctx(), editor_id).unwrap_or_default();
                            edit_ops::push_undo(&mut st, &cur_text, ab, cb);
                            b.text = formatted;
                            let clamped = byte_to_clamped_char(&b.text, cb);
                            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                                egui::text::CCursor::new(clamped),
                            )));
                            st.store(ui.ctx(), editor_id);
                            b.edited = Instant::now();
                            b.active_snippet = None;
                            changed = true;
                        }
                    }
                }
            }
        }

        if changed || manual_trigger {
            let text = self
                .scripts
                .bufs
                .get(&r)
                .map(|b| b.text.clone())
                .unwrap_or_default();
            if changed {
                if let Some(c) = crate::plugin_host::script_docs::diff(&source, &text) {
                    crate::plugin_host::script_docs::changed(r, vec![c]);
                }
                self.game.doc.set_props(
                    "Edit script",
                    vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(text.clone()))],
                    Some(format!("source:{r:?}")),
                );
            }
            let pos = word_end.map(|i| crate::plugin_host::script_docs::pos_of(&text, i));
            let typing_word = manual_trigger
                || word_end.is_some_and(|i| {
                    let c: Vec<char> = text.chars().collect();
                    i > 0 && (c[i - 1].is_alphanumeric() || c[i - 1] == '_' || c[i - 1] == '.' || c[i - 1] == ':')
                });
            let items = match (pos, typing_word) {
                (Some((line, ch)), true) => self
                    .plugins
                    .with_edit(&mut self.game.doc, |rt| {
                        let lua = &rt.lua;
                        if crate::plugin_host::api::script_editor::has_callbacks(lua).0 {
                            crate::plugin_host::api::script_editor::autocomplete(lua, r, line, ch).unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            if let Some(b) = self.scripts.bufs.get_mut(&r) {
                b.completions = items;
            }
        }

        // Apply deferred cross-tab / global actions safely outside `buf` borrow
        if let Some((al, ac, pl, pc)) = live_cursor_span {
            self.live_script_cursor_moved(r, al, ac, pl, pc);
        }
        if open_global_find {
            self.scripts.global_find.open = true;
            self.scripts.global_find.focus = true;
            self.scripts.global_find.last_query_key.clear();
        }
        if req_close_tab {
            self.scripts.close_requested = Some(r);
        }
        if req_next_tab {
            self.scripts.next_tab_requested = true;
        }
        if let Some(target) = jump_target {
            match target {
                analysis::GotoTarget::Local { line, .. } => {
                    self.scripts.goto.insert(r, line);
                }
                analysis::GotoTarget::Script(target_ref) => {
                    self.open_script.push(target_ref);
                }
                analysis::GotoTarget::Instance(target_ref) => {
                    self.game.doc.selection = vec![target_ref];
                }
            }
        }

        // Collect addon-contributed completions (`rustudio.editor.on_complete`) when refreshing.
        let mut addon_completions = Vec::new();
        if has_addon_completion_handlers && (manual_trigger || changed) {
            if let (Some(at), Some(txt)) =
                (cursor_byte, self.scripts.bufs.get(&r).map(|b| b.text.clone()))
            {
                let (ln, col) = crate::plugin_host::script_docs::pos_of(
                    &txt,
                    txt[..at.min(txt.len())].chars().count(),
                );
                let prefix = word_at_byte(&txt, at);
                addon_completions = self.ui.addon_host.collect_script_completions(
                    &script_id,
                    &txt,
                    at,
                    ln.max(1) as usize,
                    col.max(1) as usize,
                    &prefix,
                );
            }
        }

        // Update built-in + plugin + addon autocomplete state.
        if let Some(b) = self.scripts.bufs.get_mut(&r) {
            if manual_trigger {
                if let Some(at) = cursor_byte {
                    b.autocomplete.refresh(
                        &b.text,
                        at,
                        Some(&self.game.doc.dom),
                        Some(r),
                        &b.completions,
                        &ac_cfg,
                        true,
                    );
                    b.autocomplete.merge_addon_items(&addon_completions, &b.text, at);
                } else {
                    b.autocomplete.dismiss();
                }
            } else if changed {
                if color_picker_changed
                    || ac_action == autocomplete::KeyAction::Accepted
                    || !ac_cfg.enabled
                    || (!ac_cfg.on_type && !b.autocomplete.open)
                {
                    b.autocomplete.dismiss();
                } else if let Some(at) = cursor_byte {
                    b.autocomplete.refresh(
                        &b.text,
                        at,
                        Some(&self.game.doc.dom),
                        Some(r),
                        &b.completions,
                        &ac_cfg,
                        false,
                    );
                    b.autocomplete.merge_addon_items(&addon_completions, &b.text, at);
                } else {
                    b.autocomplete.dismiss();
                }
            } else if b.autocomplete.open && cursor_byte != b.autocomplete.last_cursor {
                b.autocomplete.dismiss();
            }

            // Paint inline ghost-text preview clipped to the editor viewport.
            if ac_cfg.enabled && b.autocomplete.open {
                if let (Some(rect), Some(clip)) = (caret_rect, scroll_clip) {
                    autocomplete::paint_inline_ghost(
                        &ui.painter().with_clip_rect(clip),
                        &b.text,
                        rect,
                        &b.autocomplete,
                        &font,
                        &ac_colors,
                    );
                }
            }

            // Render floating completion popup anchored at the caret (clamped above mobile IME
            // and any bottom-docked script toolbar).
            let popup_caret = caret_rect.map(|cr| {
                clamp_autocomplete_anchor(
                    cr,
                    screen_rect,
                    full_avail.max.y,
                    ime_h_raw,
                    zoom,
                    b.autocomplete.items.len(),
                )
            });
            let clicked = if !web_dom_mode && ac_cfg.enabled {
                autocomplete::show_popup(ui.ctx(), editor_id, popup_caret, &mut b.autocomplete, &font, &ac_colors)
            } else {
                None
            };

            if let Some(idx) = clicked {
                let before = b.text.clone();
                if autocomplete::accept_index(
                    ui.ctx(),
                    editor_id,
                    &mut b.text,
                    &mut b.autocomplete,
                    idx,
                    autocomplete::AcceptKey::Click,
                    &ac_cfg,
                    &indent_unit,
                    &mut b.active_snippet,
                ) {
                    b.completions.clear();
                    b.edited = Instant::now();
                    let after = b.text.clone();
                    let ime_r = caret_rect.unwrap_or(code_rect);
                    crate::android_bridge::keep_keyboard_alive();
                    ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                    ui.ctx().output_mut(|o| {
                        match &mut o.ime {
                            Some(ime) => ime.should_interrupt_composition = true,
                            None => {
                                o.ime = Some(egui::output::IMEOutput {
                                    rect: ime_r,
                                    cursor_rect: ime_r,
                                    should_interrupt_composition: true,
                                    purpose: egui::IMEPurpose::Normal,
                                });
                            }
                        }
                    });
                    ui.ctx().request_repaint();
                    if let Some(c) = crate::plugin_host::script_docs::diff(&before, &after) {
                        crate::plugin_host::script_docs::changed(r, vec![c]);
                    }
                    self.game.doc.set_props(
                        "Edit script",
                        vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(after))],
                        Some(format!("source:{r:?}")),
                    );
                }
            } else if !web_dom_mode && b.autocomplete.open {
                let now_focused = ui.ctx().memory(|m| m.has_focus(editor_id));
                if !now_focused {
                    let pointer_in_popup = b.autocomplete.popup_rect.is_some_and(|pr| {
                        ui.ctx()
                            .input(|i| i.pointer.interact_pos().is_some_and(|p| pr.contains(p)))
                    });
                    if pointer_in_popup {
                        // Touching/clicking down on a completion row fires TextEdit's
                        // `clicked_elsewhere()` before pointer-up triggers `clicked`.
                        // Keep focus AND `PlatformOutput::ime` alive on this exact frame
                        // so `eframe` never blurs the hidden input and closes the OS keyboard.
                        let ime_r = caret_rect.unwrap_or(code_rect);
                        crate::android_bridge::keep_keyboard_alive();
                        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                        ui.ctx().output_mut(|o| {
                            if o.ime.is_none() {
                                o.ime = Some(egui::output::IMEOutput {
                                    rect: ime_r,
                                    cursor_rect: ime_r,
                                    should_interrupt_composition: false,
                                    purpose: egui::IMEPurpose::Normal,
                                });
                            }
                        });
                    } else {
                        b.autocomplete.dismiss();
                    }
                }
            }
        }

        // Update Roblox Studio Code Assist (inline AI suggestions): typing-through cache,
        // debounce scheduling, background HTTP + SignalR streaming dispatch, ghost rendering & tooltip.
        let mut ca_should_fire: Option<(code_assist::TriggerReason, code_assist::LangContextType, usize)> = None;
        let mut ca_tooltip_accepted = false;
        let now_focused_ca = ui.ctx().memory(|m| m.has_focus(editor_id));
        if let Some(b) = self.scripts.bufs.get_mut(&r) {
            if !ca_cfg.enabled {
                b.code_assist.clear_all();
            } else {
                let manual_ca = ca_action == code_assist::KeyAction::ManualInvoke || ca_footer_trigger;
                let ca_accepted_now = ca_action == code_assist::KeyAction::Accepted;
                if manual_ca {
                    if let Some(at) = cursor_byte {
                        let ctx_type = code_assist::classify_lang_context(&b.text, at);
                        b.code_assist.clear_all();
                        b.code_assist.debounce = Some(code_assist::PendingDebounce {
                            fire_at: Instant::now(),
                            reason: code_assist::TriggerReason::Manual,
                            ctx_type,
                            cursor_byte: at,
                            text_len: b.text.len(),
                        });
                        ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                    }
                } else if ca_accepted_now {
                    // If SignalR streaming already populated a continuation chunk, it is now
                    // active in `b.code_assist.cache`; otherwise schedule follow-up on commit.
                    if !b.code_assist.has_ghost_text() && ca_cfg.auto_trigger && ca_signed_in {
                        if let Some(at) = cursor_byte {
                            let ctx_type = code_assist::classify_lang_context(&b.text, at);
                            b.code_assist.debounce = Some(code_assist::PendingDebounce {
                                fire_at: Instant::now() + Duration::from_millis(299),
                                reason: code_assist::TriggerReason::OnCommit,
                                ctx_type,
                                cursor_byte: at,
                                text_len: b.text.len(),
                            });
                        }
                    }
                } else if changed {
                    let mut cache_kept = false;
                    if let Some(cache) = b.code_assist.cache.as_mut() {
                        if let Some((start, removed, inserted)) =
                            code_assist::single_span_diff(&pre_ca_text, &b.text)
                        {
                            let ok = if removed.is_empty() && !inserted.is_empty() {
                                cache.update_by_inserting(start, inserted)
                            } else if inserted.is_empty() && !removed.is_empty() {
                                cache.update_by_removing(start, removed)
                            } else {
                                false
                            };
                            if ok && !cache.effective().is_empty() {
                                cache_kept = true;
                            }
                        }
                    }
                    if !cache_kept {
                        b.code_assist.clear_all();
                        if ca_cfg.auto_trigger
                            && ca_signed_in
                            && !color_picker_changed
                            && !b.text.trim().is_empty()
                        {
                            if let Some(at) = cursor_byte {
                                let ctx_type = code_assist::classify_lang_context(&b.text, at);
                                let reason = if b.autocomplete.open {
                                    code_assist::TriggerReason::WithAutocomplete
                                } else {
                                    code_assist::TriggerReason::OnType
                                };
                                let delay_ms = reason.debounce_ms(ctx_type);
                                b.code_assist.debounce = Some(code_assist::PendingDebounce {
                                    fire_at: Instant::now() + Duration::from_millis(delay_ms),
                                    reason,
                                    ctx_type,
                                    cursor_byte: at,
                                    text_len: b.text.len(),
                                });
                            }
                        }
                    }
                } else {
                    let cursor_moved = cursor_byte != b.code_assist.last_cursor_byte;
                    let ptr_in_tooltip = b.code_assist.tooltip_rect.is_some_and(|tr| {
                        ui.ctx()
                            .input(|i| i.pointer.interact_pos().is_some_and(|p| tr.contains(p)))
                    });
                    if cursor_moved || (!now_focused_ca && !ptr_in_tooltip && !ca_footer_trigger) {
                        b.code_assist.clear_all();
                    }
                }

                b.code_assist.last_text = Some(b.text.clone());
                b.code_assist.last_cursor_byte = cursor_byte;

                // Check if pending debounce is ready to dispatch.
                if let Some(pending) = b.code_assist.debounce.as_ref() {
                    if Instant::now() >= pending.fire_at {
                        let p = b.code_assist.debounce.take().unwrap();
                        if b.text.len() == p.text_len && cursor_byte == Some(p.cursor_byte) {
                            ca_should_fire = Some((p.reason, p.ctx_type, p.cursor_byte));
                        }
                    }
                }

                // Paint inline AI ghost text & floating Studio action tooltip.
                // Yield EOL inline slot when standard autocomplete is actively painting an EOL preview.
                let ac_eol_ghost = ac_cfg.enabled
                    && b.autocomplete.open
                    && b.autocomplete.selected_item().is_some()
                    && cursor_byte.is_some_and(|cb| !code_assist::is_inline_request(&b.text, cb));
                if !ac_eol_ghost {
                    if let (Some(cr), Some(clip), Some(cb)) = (caret_rect, scroll_clip, cursor_byte) {
                        let gpos = galley_pos.unwrap_or_else(|| egui::pos2(code_rect.min.x + 48.0, cr.min.y));
                        let tip_act = code_assist::paint_ghost_and_tooltip(
                            ui.ctx(),
                            ui.painter(),
                            clip,
                            editor_id,
                            &b.text,
                            cb,
                            cr,
                            gpos,
                            row_h,
                            &font,
                            bg,
                            script_theme.comment.color,
                            b.autocomplete.open,
                            &mut b.code_assist,
                        );
                        match tip_act {
                            code_assist::TooltipAction::Accept => {
                                let before = b.text.clone();
                                if code_assist::commit_ghost_text(
                                    ui.ctx(),
                                    editor_id,
                                    &mut b.text,
                                    &mut b.code_assist,
                                ) {
                                    b.edited = Instant::now();
                                    b.autocomplete.dismiss();
                                    let after = b.text.clone();
                                    if let Some(c) = crate::plugin_host::script_docs::diff(&before, &after) {
                                        crate::plugin_host::script_docs::changed(r, vec![c]);
                                    }
                                    ca_tooltip_accepted = true;
                                }
                            }
                            code_assist::TooltipAction::Dismiss => {
                                b.code_assist.clear_all();
                                ui.ctx().memory_mut(|m| m.request_focus(editor_id));
                            }
                            code_assist::TooltipAction::None => {}
                        }
                    }
                }
            }
        }

        if ca_tooltip_accepted {
            if let Some(after) = self.scripts.bufs.get(&r).map(|b| b.text.clone()) {
                self.game.doc.set_props(
                    "Edit script",
                    vec![(r, rbx_dom_weak::ustr("Source"), Variant::String(after))],
                    Some(format!("source:{r:?}")),
                );
            }
        }

        // Dispatch ready Code Assist request to the background worker (HTTP + SignalR streaming).
        if let Some((reason, ctx_type, at)) = ca_should_fire {
            if !self.scripts.code_assist.is_signed_in() {
                if reason.is_manual() {
                    if let Some(b) = self.scripts.bufs.get_mut(&r) {
                        b.code_assist.last_status_msg = Some((
                            "Sign in to Roblox to use Code Assist".into(),
                            Instant::now(),
                        ));
                    }
                }
            } else {
                let (cur_text, related_owned, live_sources) = {
                    let cur = self
                        .scripts
                        .bufs
                        .get(&r)
                        .map(|b| b.text.clone())
                        .unwrap_or_default();
                    let rel: Vec<(Ref, String, usize, Instant)> = self
                        .scripts
                        .bufs
                        .iter()
                        .filter(|(&other_ref, _)| other_ref != r)
                        .map(|(&other_ref, ob)| {
                            let oc = ob.code_assist.last_cursor_byte.unwrap_or(ob.text.len());
                            (other_ref, ob.text.clone(), oc, ob.edited)
                        })
                        .collect();
                    let live: HashMap<Ref, String> = self
                        .scripts
                        .bufs
                        .iter()
                        .map(|(&sr, sb)| (sr, sb.text.clone()))
                        .collect();
                    (cur, rel, live)
                };
                let related_refs: Vec<code_assist::RelatedTabSnapshot<'_>> = related_owned
                    .iter()
                    .map(|(sr, txt, cb, ed)| code_assist::RelatedTabSnapshot {
                        script_ref: *sr,
                        text: txt.as_str(),
                        cursor_byte: *cb,
                        last_edited: *ed,
                    })
                    .collect();
                let req = code_assist::build_request(
                    &self.game.doc.dom,
                    r,
                    &cur_text,
                    at,
                    ctx_type,
                    &related_refs,
                    &live_sources,
                );
                let req_id = req.request_id.clone();
                if self.scripts.code_assist.send_request(r, req, reason.is_manual()) {
                    if let Some(b) = self.scripts.bufs.get_mut(&r) {
                        b.code_assist.in_flight = Some(code_assist::InFlightRequest {
                            request_id: req_id,
                            anchor_byte: at,
                            started_at: Instant::now(),
                            manual: reason.is_manual(),
                            got_stream_first: false,
                            text_snapshot_len: cur_text.len(),
                        });
                    }
                }
            }
        }

        if web_dom_mode {
            if let Some(b) = self.scripts.bufs.get(&r) {
                let dom_script_id = format!("{r:?}");
                let text_version = web_dom::current_version_for(&dom_script_id, &b.text);
                let dom_diags: Vec<web_dom::DomDiag> = all_diags
                    .iter()
                    .map(|d| web_dom::DomDiag {
                        line: d.line.max(1),
                        severity: if d.severity == runtime::DiagSeverity::Error {
                            "error"
                        } else {
                            "warning"
                        },
                    })
                    .collect();
                let dom_ac_items: Vec<web_dom::DomAutocompleteItem> = if b.autocomplete.open {
                    b.autocomplete
                        .items
                        .iter()
                        .take(24)
                        .map(|it| web_dom::DomAutocompleteItem {
                            label: it.label.clone(),
                            detail: it.detail.clone(),
                            kind: Self::dom_ac_kind_badge(it.kind),
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                web_dom::queue_frame(web_dom::WebDomFrame {
                    script_ref: r,
                    script_id: dom_script_id,
                    host_layer_id: ui.layer_id(),
                    code_rect,
                    text: b.text.clone(),
                    text_version,
                    font_pt: font.size,
                    tab_size: file_indent.width.max(1),
                    read_only: false,
                    theme: script_theme,
                    diags: dom_diags,
                    ac_open: b.autocomplete.open && !dom_ac_items.is_empty(),
                    ac_selected: b.autocomplete.selected,
                    ac_items: dom_ac_items,
                    goto_line: goto,
                    scroll_top_line: dom_scroll_top_line,
                    set_cursor: None,
                    open_find: false,
                    request_focus: false,
                });
            }
        }

        if let Some(b) = self.scripts.bufs.get(&r) {
            if b.code_assist.needs_repaint() {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            } else if buf_needs_repaint(Some(b)) {
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
        }
    }

    /// Global Find in All Scripts (`Ctrl+Shift+F`) modal window.
    pub fn script_global_find_ui(&mut self, ctx: &egui::Context) {
        let open_shortcut = ctx.input_mut(|i| {
            i.consume_shortcut(&egui::KeyboardShortcut::new(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                egui::Key::F,
            ))
        });
        if open_shortcut {
            self.scripts.global_find.open = true;
            self.scripts.global_find.focus = true;
            self.scripts.global_find.last_query_key.clear();
        }
        if !self.scripts.global_find.open {
            return;
        }
        let dom = &self.game.doc.dom;
        let live_bufs: HashMap<Ref, String> = self
            .scripts
            .bufs
            .iter()
            .map(|(&r, b)| (r, b.text.clone()))
            .collect();
        if let Some((script_ref, line)) = decor::draw_global_find_window(
            ctx,
            &mut self.scripts.global_find,
            |q, mc, ww| edit_ops::search_all_scripts(dom, &live_bufs, q, mc, ww),
        ) {
            self.open_script.push(script_ref);
            self.scripts.goto.insert(script_ref, line);
            self.scripts.global_find.open = false;
        }
    }

    /// Opens the script at instance path `path` (as the profiler names it),
    /// at `line` if given. False when no script has that path.
    pub fn open_script_named(&mut self, path: &str, line: Option<u32>) -> bool {
        let found = self
            .game
            .doc
            .dom
            .descendants()
            .filter(|i| matches!(i.class.as_str(), "Script" | "LocalScript" | "ModuleScript"))
            .map(|i| i.referent())
            .find(|&r| self.full_name(r) == path);
        match found {
            Some(r) => {
                self.open_script.push(r);
                if let Some(l) = line {
                    self.scripts.goto.insert(r, l as usize);
                }
                true
            }
            None => {
                self.warn(format!("MicroProfiler: no script named {path} in the DataModel being shown"));
                false
            }
        }
    }

    pub(crate) fn full_name(&self, r: Ref) -> String {
        let root = self.game.doc.dom.root_ref();
        let mut parts = Vec::new();
        let mut cur = r;
        while let Some(i) = self.game.doc.dom.get_by_ref(cur) {
            if cur == root {
                break;
            }
            parts.push(i.name.clone());
            cur = i.parent();
        }
        parts.reverse();
        parts.join(".")
    }
}

fn finalize_color_picker_undo(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &str,
    picker: &color_swatches::ColorPickerPopup,
) {
    if !picker.undo_pushed || text == picker.original_text {
        return;
    }
    let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
    let len = text.chars().count();
    let cur = st
        .cursor
        .char_range()
        .map(|cr| {
            egui::text::CCursorRange::two(
                egui::text::CCursor::new(cr.secondary.index.0.min(len)),
                egui::text::CCursor::new(cr.primary.index.0.min(len)),
            )
        })
        .unwrap_or_else(|| egui::text::CCursorRange::one(egui::text::CCursor::new(len)));
    let mut undoer = st.undoer();
    undoer.add_undo(&(cur, text.to_owned()));
    st.set_undoer(undoer);
    st.store(ctx, editor_id);
}

fn apply_color_picker_edit(
    ctx: &egui::Context,
    editor_id: egui::Id,
    text: &mut String,
    picker: &mut color_swatches::ColorPickerPopup,
    new_literal: &str,
) -> bool {
    if picker.range.end > text.len()
        || !text.is_char_boundary(picker.range.start)
        || !text.is_char_boundary(picker.range.end)
        || &text[picker.range.clone()] != picker.last_literal.as_str()
    {
        return false;
    }
    if picker.last_literal == new_literal {
        return false;
    }

    let mut st = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
    let old_char_len = text.chars().count();
    let cur_range = st.cursor.char_range().unwrap_or_else(|| {
        let at = text[..picker.range.start].chars().count();
        egui::text::CCursorRange::one(egui::text::CCursor::new(at))
    });

    if !picker.undo_pushed {
        let mut undoer = st.undoer();
        undoer.add_undo(&(cur_range, text.clone()));
        st.set_undoer(undoer);
        picker.undo_pushed = true;
    }

    let start_char = text[..picker.range.start].chars().count();
    let old_end_char = text[..picker.range.end].chars().count();
    text.replace_range(picker.range.clone(), new_literal);
    picker.range = picker.range.start..(picker.range.start + new_literal.len());
    picker.last_literal = new_literal.to_string();

    let new_end_char = text[..picker.range.end].chars().count();
    let new_char_len = text.chars().count();
    let delta = new_end_char as isize - old_end_char as isize;
    let adjust = |idx: usize| -> usize {
        let idx = idx.min(old_char_len);
        if idx >= old_end_char {
            ((idx as isize + delta).max(0) as usize).min(new_char_len)
        } else if idx > start_char {
            new_end_char.min(new_char_len)
        } else {
            idx.min(new_char_len)
        }
    };
    let next_cur = egui::text::CCursorRange::two(
        egui::text::CCursor::new(adjust(cur_range.secondary.index.0)),
        egui::text::CCursor::new(adjust(cur_range.primary.index.0)),
    );
    st.cursor.set_char_range(Some(next_cur));
    st.store(ctx, editor_id);
    true
}

fn buf_needs_repaint(b: Option<&ScriptBuf>) -> bool {
    b.is_some_and(|b| b.checked.as_deref() != Some(b.text.as_str()))
}

// ------------------------------------------------------------------ Phase 2B addon helpers

fn load_cursor_bytes(ctx: &egui::Context, editor_id: egui::Id, text: &str) -> (usize, usize) {
    let Some(st) = egui::TextEdit::load_state(ctx, editor_id) else {
        return (0, 0);
    };
    let Some(cr) = st.cursor.char_range() else {
        return (0, 0);
    };
    let char_to_byte = |ci: usize| {
        text.char_indices()
            .nth(ci)
            .map_or(text.len(), |(idx, _)| idx)
    };
    (char_to_byte(cr.primary.index.0), char_to_byte(cr.secondary.index.0))
}

fn byte_of_char(text: &str, ch: usize) -> usize {
    text.char_indices().nth(ch).map_or(text.len(), |(i, _)| i)
}

fn clamp_char_boundary(text: &str, byte: usize) -> usize {
    let mut b = byte.min(text.len());
    while b > 0 && !text.is_char_boundary(b) {
        b -= 1;
    }
    b
}

fn byte_to_clamped_char(text: &str, byte: usize) -> usize {
    let b = clamp_char_boundary(text, byte);
    text[..b].chars().count()
}

fn apply_addon_text_edits(text: &mut String, edits: &[crate::addons::host::ScriptTextEdit]) {
    let mut sorted: Vec<&crate::addons::host::ScriptTextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| b.start.cmp(&a.start).then_with(|| b.end.cmp(&a.end)));
    for e in sorted {
        let s = clamp_char_boundary(text, e.start);
        let end = clamp_char_boundary(text, e.end.max(s));
        text.replace_range(s..end, &e.text);
    }
}

fn word_at_byte(text: &str, byte: usize) -> String {
    let bytes = text.as_bytes();
    let idx = byte.min(bytes.len());
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut s = idx;
    while s > 0 && is_id(bytes[s - 1]) {
        s -= 1;
    }
    let mut e = idx;
    while e < bytes.len() && is_id(bytes[e]) {
        e += 1;
    }
    text.get(s..e).unwrap_or("").to_string()
}

fn clamp_autocomplete_anchor(
    caret: egui::Rect,
    screen: egui::Rect,
    editor_bottom: f32,
    ime_h_raw: f32,
    zoom: f32,
    item_count: usize,
) -> egui::Rect {
    if ime_h_raw <= 0.0 || item_count == 0 {
        return caret;
    }
    const ROW_H: f32 = 22.0;
    const MAX_ROWS: usize = 10;
    const POPUP_W: f32 = 340.0;
    let ime_h = ime_h_raw / zoom.max(0.5);
    let visible_bottom = (screen.bottom() - ime_h - 4.0)
        .min(editor_bottom)
        .max(screen.top() + 56.0);
    let raw_bottom = (screen.bottom() - ime_h_raw - 4.0).max(screen.top() + 56.0);
    let raw_avail_h = (raw_bottom - screen.top() - 8.0).max(ROW_H + 6.0);
    let raw_max_rows = ((raw_avail_h - 6.0) / ROW_H).floor().max(1.0) as usize;
    let visible_rows = item_count.min(MAX_ROWS).min(raw_max_rows);
    let popup_h = visible_rows as f32 * ROW_H + 6.0;
    let popup_w = POPUP_W.min((screen.width() - 16.0).max(160.0));

    if caret.bottom() + 2.0 + popup_h <= visible_bottom {
        return caret;
    }
    let desired_top = if caret.top() - popup_h - 2.0 >= screen.top() + 4.0 {
        (caret.top() - popup_h - 2.0).min((visible_bottom - popup_h).max(screen.top() + 4.0))
    } else {
        (visible_bottom - popup_h).max(screen.top() + 4.0)
    };
    let mut x = caret.left();
    if desired_top + popup_h > caret.top() && desired_top < caret.bottom() {
        if caret.right() + 12.0 + popup_w <= screen.right() - 4.0 {
            x = caret.right() + 12.0;
        }
    }
    let anchor_bottom = desired_top - 2.0;
    egui::Rect::from_min_max(
        egui::pos2(x, anchor_bottom - caret.height()),
        egui::pos2(x + caret.width(), anchor_bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let t = tokenize("local x = 5 -- hi\nprint(\"a\")");
        let kinds: Vec<Tok> = t
            .iter()
            .filter(|(_, k)| *k != Tok::Plain || false)
            .map(|(_, k)| *k)
            .collect();
        assert_eq!(kinds[0], Tok::Keyword);
        assert!(
            kinds.contains(&Tok::Num)
                && kinds.contains(&Tok::Comment)
                && kinds.contains(&Tok::Str)
                && kinds.contains(&Tok::Global)
        );
    }

    #[test]
    fn syntax_error_line() {
        let e = runtime::check_syntax("local a = 1\nlocal = 2\n", "Workspace.S").unwrap();
        assert_eq!(e.0, 2, "{e:?}");
    }

    #[test]
    fn diagnostics_report_multiple_syntax_errors_and_warnings() {
        let src = "wait(1)\nlocal a = 1\ne\npoop\nlocal x = task.wait(1)\nshared.po\n";
        let diags = runtime::check_diagnostics(src, "Workspace.S");
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == runtime::DiagSeverity::Error)
            .collect();
        let warnings: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == runtime::DiagSeverity::Warning)
            .collect();
        assert!(errors.len() >= 3, "expected multiple syntax errors, got {errors:?}");
        assert_eq!(warnings.len(), 1, "expected 1 deprecation warning for bare wait(), got {warnings:?}");
        assert_eq!(warnings[0].line, 1);
    }

    #[test]
    fn shift_click_preserves_selection_across_rapid_clicks_and_focus_loss() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("shift_click_test_ed");
        let mut text = "alpha beta gamma delta\nepsilon zeta eta theta".to_string();

        let mut step = |events: Vec<egui::Event>, time: f64| -> (Arc<egui::Galley>, egui::Pos2) {
            let mut raw = egui::RawInput::default();
            raw.time = Some(time);
            raw.events = events;
            raw.focused = true;
            let mut res = None;
            let mut full = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let out = egui::TextEdit::multiline(&mut text).id(id).show(ui);
                    res = Some((out.galley, out.galley_pos));
                });
            });
            full.textures_delta.clear();
            res.unwrap()
        };

        let (g, gp) = step(vec![], 0.0);
        let pos_of = |ch: usize| {
            let r = g.pos_from_cursor(egui::text::CCursor::new(ch));
            gp + r.center().to_vec2()
        };
        let p0 = pos_of(0);
        let p1 = pos_of(12);
        let p2 = pos_of(14);
        let p3 = pos_of(30);

        // 1. Click at char 0
        step(
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            1.0,
        );
        step(
            vec![egui::Event::PointerButton {
                pos: p0,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            1.05,
        );

        // 2. Shift+Click at char 12
        step(
            vec![
                egui::Event::PointerMoved(p1),
                egui::Event::PointerButton {
                    pos: p1,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::SHIFT,
                },
            ],
            1.1,
        );
        step(
            vec![egui::Event::PointerButton {
                pos: p1,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::SHIFT,
            }],
            1.15,
        );

        // 3. Rapid second Shift+Click right next to p1 (within 0.4s & 6px) must NOT trigger double-click!
        step(
            vec![
                egui::Event::PointerMoved(p2),
                egui::Event::PointerButton {
                    pos: p2,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::SHIFT,
                },
            ],
            1.2,
        );
        let st = egui::TextEdit::load_state(&ctx, id).unwrap();
        let cr = st.cursor.char_range().unwrap();
        let (lo, hi) = (cr.primary.index.0.min(cr.secondary.index.0), cr.primary.index.0.max(cr.secondary.index.0));
        assert_eq!(lo, 0, "rapid Shift+Click must keep anchor at 0, got {cr:?}");
        assert!(hi >= 12, "rapid Shift+Click must extend selection past 12, got {cr:?}");

        // 4. Briefly surrender focus (e.g. clicking scrollbar), then Shift+Click further down -> anchor MUST survive!
        ctx.memory_mut(|m| m.surrender_focus(id));
        step(vec![], 2.0);
        step(
            vec![
                egui::Event::PointerMoved(p3),
                egui::Event::PointerButton {
                    pos: p3,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::SHIFT,
                },
            ],
            2.1,
        );
        let st2 = egui::TextEdit::load_state(&ctx, id).unwrap();
        let cr2 = st2.cursor.char_range().unwrap();
        let (lo2, hi2) = (cr2.primary.index.0.min(cr2.secondary.index.0), cr2.primary.index.0.max(cr2.secondary.index.0));
        assert_eq!(lo2, 0, "Shift+Click after focus loss must keep anchor at 0, got {cr2:?}");
        assert!(hi2 >= 25, "Shift+Click after focus loss must extend to ~30, got {cr2:?}");
    }

    #[test]
    fn expanded_tokenizer_classifies_all_luau_token_kinds() {
        let src = "export type Foo = number\nlocal x: Foo = true\nself:Run(\"hi\\n\")\nobj.Prop = foo(1)";
        let toks: Vec<(&str, Tok)> = tokenize_highlight(src)
            .into_iter()
            .filter(|(r, t)| !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
            .map(|(r, t)| (&src[r], t))
            .collect();

        assert!(toks.contains(&("export", Tok::TypeKeyword)));
        assert!(toks.contains(&("type", Tok::TypeKeyword)));
        assert!(toks.contains(&("true", Tok::BoolNil)));
        assert!(toks.contains(&("Foo", Tok::TypeAnnotation)));
        assert!(toks.contains(&("self", Tok::SelfVar)));
        assert!(toks.contains(&("Run", Tok::MethodCall)));
        assert!(toks.contains(&("\\n", Tok::StringEscape)));
        assert!(toks.contains(&("Prop", Tok::Property)));
        assert!(toks.contains(&("foo", Tok::FunctionCall)));
        assert!(toks.contains(&("(", Tok::Bracket)));
        assert!(toks.contains(&(")", Tok::Bracket)));
    }

    #[test]
    fn highlight_tokenizer_handles_const_attributes_and_interpolated_strings() {
        let src = "@native\nconst TAG = `f\\0{foo(1)}`\nlocal const = 1\nif const then print(t.const) end";
        let raw = tokenize_highlight(src);
        // Contiguous byte coverage with no gaps or overlaps.
        let mut cursor = 0usize;
        for (r, _) in &raw {
            assert_eq!(r.start, cursor, "gap or overlap in highlight tokens: {raw:?}");
            cursor = r.end;
        }
        assert_eq!(cursor, src.len());

        let toks: Vec<(&str, Tok)> = raw
            .into_iter()
            .filter(|(r, t)| !(*t == Tok::Plain && src[r.clone()].trim().is_empty()))
            .map(|(r, t)| (&src[r], t))
            .collect();
        assert!(toks.contains(&("native", Tok::TypeKeyword)), "{toks:?}");
        assert!(toks.contains(&("const", Tok::Keyword)), "{toks:?}");
        assert!(toks.contains(&("\\0", Tok::StringEscape)), "{toks:?}");
        assert!(toks.contains(&("foo", Tok::FunctionCall)), "{toks:?}");
        assert!(toks.contains(&("const", Tok::Plain)), "{toks:?}");
        assert!(toks.contains(&("const", Tok::Property)), "{toks:?}");
    }

    #[test]
    fn script_theme_applies_token_bold_italic_underline_and_colors() {
        let mut st = rustudio_addons::ScriptTheme::base_light();
        st.tokens.keyword.bold = true;
        st.tokens.comment.italic = true;
        st.tokens.comment.underline = true;
        let resolved = ResolvedScriptTheme::from_addon(&st);
        let job = highlight_with_theme(
            "local x = 1 -- note",
            &[],
            None,
            &[],
            None,
            FontId::monospace(13.0),
            &resolved,
        );
        let kw_sec = job
            .sections
            .iter()
            .find(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0] == "local")
            .unwrap();
        assert_eq!(kw_sec.format.font_id.family, egui::FontFamily::Name("mono-bold".into()));
        assert_eq!(kw_sec.format.color, crate::addons::rgba_to_color32(st.tokens.keyword.color));

        let cmt_sec = job
            .sections
            .iter()
            .find(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0] == "-- note")
            .unwrap();
        assert!(cmt_sec.format.italics);
        assert_ne!(cmt_sec.format.underline, Stroke::NONE);
    }

    #[test]
    fn color_swatch_leading_space_preserves_galley_caret_positions() {
        let src = "local a, b = Color3.fromRGB(255, 0, 0), Color3.fromHex(\"#00FF00\")";
        let swatches = color_swatches::find_swatches(src);
        assert_eq!(swatches.len(), 2);
        let starts: Vec<usize> = swatches.iter().map(|s| s.range.start).collect();
        let slot_w = color_swatches::swatch_slot_width(11.0);
        let resolved = ResolvedScriptTheme::from_addon(&rustudio_addons::ScriptTheme::base_dark());

        let job = highlight_with_theme_and_swatches(
            src,
            &[],
            None,
            &[],
            None,
            &starts,
            slot_w,
            FontId::monospace(14.0),
            &resolved,
        );
        // Zero bytes inserted or removed: TextEdit byte/char offsets stay 1:1.
        assert_eq!(job.text, src);

        let ctx = egui::Context::default();
        let mut galley_opt: Option<Arc<egui::Galley>> = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            galley_opt = Some(ui.fonts_mut(|f| f.layout_job(job.clone())));
        })
        .textures_delta
        .clear();
        let galley = galley_opt.expect("galley laid out");
        let c0 = src[..swatches[0].range.start].chars().count();
        let c1 = src[..swatches[1].range.start].chars().count();
        let before_c0 = galley.pos_from_cursor(egui::text::CCursor::new(c0 - 1));
        let at_c0 = galley.pos_from_cursor(egui::text::CCursor::new(c0));
        let at_c1 = galley.pos_from_cursor(egui::text::CCursor::new(c1));
        assert!(
            at_c0.min.x - before_c0.min.x >= slot_w,
            "first Color3 must have leading_space gap before 'C'"
        );
        assert!(
            at_c1.min.x > at_c0.min.x + slot_w,
            "second Color3 on same line must sit cleanly after first call"
        );
        // Round-trip cursor_from_pos at every character index in the line.
        for ch_idx in 0..=src.chars().count() {
            let p = galley.pos_from_cursor(egui::text::CCursor::new(ch_idx));
            let back = galley.cursor_from_pos(egui::vec2(p.min.x + 0.2, p.center().y));
            assert_eq!(
                back.index.0, ch_idx,
                "cursor_from_pos drifted at char index {ch_idx}"
            );
        }
    }

    #[test]
    fn color_picker_live_edits_undo_in_single_step() {
        let ctx = egui::Context::default();
        let editor_id = egui::Id::new("test_color_picker_undo");
        let mut text = "local c = Color3.fromRGB(255, 0, 0)\nprint(c)".to_string();
        let orig = text.clone();
        let sw = color_swatches::find_swatches(&text).remove(0);

        let mut st = egui::text_edit::TextEditState::default();
        let end_char = text.chars().count();
        st.cursor
            .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(end_char))));
        st.store(&ctx, editor_id);

        let mut picker = color_swatches::ColorPickerPopup::open(
            &sw,
            &text,
            egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(11.0, 11.0)),
            1,
        );

        // Simulate multiple live drag frames with varying literal lengths.
        assert!(apply_color_picker_edit(&ctx, editor_id, &mut text, &mut picker, "Color3.fromRGB(1, 2, 3)"));
        assert!(apply_color_picker_edit(&ctx, editor_id, &mut text, &mut picker, "Color3.fromRGB(12, 34, 56)"));
        assert!(apply_color_picker_edit(&ctx, editor_id, &mut text, &mut picker, "Color3.fromRGB(128, 200, 255)"));
        assert_eq!(text, "local c = Color3.fromRGB(128, 200, 255)\nprint(c)");
        finalize_color_picker_undo(&ctx, editor_id, &text, &picker);

        // One Ctrl+Z must revert the entire drag session back to the original script.
        let mut st = egui::TextEdit::load_state(&ctx, editor_id).unwrap();
        let cur = st.cursor.char_range().unwrap();
        let mut undoer = st.undoer();
        let undone = undoer
            .undo(&(cur, text.clone()))
            .cloned()
            .expect("undo entry exists");
        assert_eq!(undone.1, orig);

        // One Redo must restore the final color.
        let redone = undoer
            .redo(&undone)
            .cloned()
            .expect("redo entry exists");
        assert_eq!(redone.1, "local c = Color3.fromRGB(128, 200, 255)\nprint(c)");
        st.set_undoer(undoer);
        st.store(&ctx, editor_id);
    }

    #[test]
    fn cursor_movement_does_not_create_phantom_undo_or_clear_redo() {
        use egui::text::{CCursor, CCursorRange};

        let mut st = egui::text_edit::TextEditState::default();
        let mut undoer = st.undoer();

        let c0 = CCursorRange::one(CCursor::new(0));
        let c5 = CCursorRange::one(CCursor::new(5));
        let c11 = CCursorRange::one(CCursor::new(11));
        let c2 = CCursorRange::one(CCursor::new(2));

        // Initial state at t=0.0
        undoer.feed_state(0.0, &(c0, "hello".to_string()));
        assert!(!undoer.has_undo(&(c0, "hello".to_string())));

        // Moving the cursor and waiting past stable_time (1s) must NOT create an undo entry.
        undoer.feed_state(0.5, &(c5, "hello".to_string()));
        undoer.feed_state(2.5, &(c5, "hello".to_string()));
        assert!(!undoer.has_undo(&(c5, "hello".to_string())));
        assert!(undoer.undo(&(c5, "hello".to_string())).is_none());

        // Edit text -> wait past stable_time so it becomes a committed undo point.
        undoer.feed_state(3.0, &(c11, "hello world".to_string()));
        undoer.feed_state(4.5, &(c11, "hello world".to_string()));
        assert!(undoer.has_undo(&(c11, "hello world".to_string())));

        // Move the cursor around WITHOUT editing and wait past stable_time.
        undoer.feed_state(5.0, &(c2, "hello world".to_string()));
        undoer.feed_state(7.0, &(c0, "hello world".to_string()));

        // Pressing Undo once must immediately revert the text in 1 step (no phantom cursor-only undo).
        let undone = undoer
            .undo(&(c0, "hello world".to_string()))
            .cloned()
            .expect("single undo should revert text");
        assert_eq!(undone.1, "hello");
        assert!(!undoer.has_undo(&undone));
        assert!(undoer.has_redo(&undone));

        // Moving the cursor around after Undo must NOT clear the redo stack.
        undoer.feed_state(7.5, &(c2, "hello".to_string()));
        undoer.feed_state(9.5, &(c5, "hello".to_string()));
        assert!(undoer.has_redo(&(c5, "hello".to_string())));

        // Redo restores the edited text immediately.
        let redone = undoer
            .redo(&(c5, "hello".to_string()))
            .cloned()
            .expect("redo should survive cursor movement");
        assert_eq!(redone.1, "hello world");

        // Undo again, then push a brand-new edit via add_undo -> redos must be cleared.
        let undone2 = undoer.undo(&redone).cloned().expect("second undo");
        assert!(undoer.has_redo(&undone2));
        undoer.add_undo(&(c5, "hello!".to_string()));
        assert!(!undoer.has_redo(&(c5, "hello!".to_string())));

        st.set_undoer(undoer);
    }

    #[test]
    fn large_script_retains_viewport_highlighting_and_multiline_comment_state() {
        let st = ResolvedScriptTheme::from_addon(&rustudio_addons::ScriptTheme::base_dark());
        let kw_color = st.style_for(Tok::Keyword).color;
        let cmt_color = st.style_for(Tok::Comment).color;

        // Build a >100 KiB script with a multiline `--[[ ... ]]` comment crossing
        // 64-line chunk boundaries (opens on line 90, closes on line 220).
        let mut src = String::with_capacity(120 * 1024);
        for line in 0..4000usize {
            if line == 90 {
                src.push_str("--[[ start of long block comment across chunks\n");
            } else if line > 90 && line < 220 {
                src.push_str("local inside_comment = 12345 -- still inside block comment\n");
            } else if line == 220 {
                src.push_str("end of block comment ]]\n");
            } else {
                src.push_str("local value_item = math.max(1, 2) -- normal code line\n");
            }
        }
        assert!(src.len() > 100 * 1024, "expected >100 KiB script, got {}", src.len());

        let idx = MultilineIndex::build(&src, hash_str_u64(&src));
        assert_eq!(idx.chunk_states[0], MultilineState::Normal);
        // Chunk 2 starts at line 128, which is inside the `--[[` opened on line 90.
        assert_eq!(idx.chunk_states[2], MultilineState::LongComment(0));

        // Scroll viewport so the visible window starts at chunk 2 (line 128) and spans past line 220.
        let row_h = 18.0_f32;
        let scroll_y = 240.0 * row_h; // raw_start = 140 -> snapped to 128
        let viewport_h = 30.0 * row_h;
        let win = idx.window_for_viewport(src.len(), scroll_y, viewport_h, row_h);
        assert_eq!(win.start_line, 128);
        assert_eq!(win.init_state, MultilineState::LongComment(0));

        let job = highlight_with_theme_and_swatches_windowed(
            &src,
            &[],
            None,
            &[],
            None,
            &[],
            0.0,
            FontId::monospace(13.0),
            &st,
            Some(win),
            Some(&idx.line_starts),
        );
        assert_eq!(job.text, src);
        assert!(job.sections.len() > 3, "expected highlighted sections in viewport");

        // Line 150 (inside the comment, after chunk boundary 128) must be colored as Comment.
        let line150_byte = idx.line_starts[150];
        let sec_150 = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= line150_byte && line150_byte < s.byte_range.end.0)
            .expect("section covering line 150");
        assert_eq!(
            sec_150.format.color, cmt_color,
            "line 150 inside multiline comment across chunk boundary must use comment color"
        );

        // Line 230 (after `]]` on line 220, inside the visible window) must highlight `local` as Keyword.
        let line230_byte = idx.line_starts[230];
        let sec_230 = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= line230_byte && line230_byte < s.byte_range.end.0)
            .expect("section covering line 230");
        assert_eq!(
            sec_230.format.color, kw_color,
            "line 230 after closing `]]` must restore keyword highlighting"
        );
    }

    #[test]
    fn long_data_line_stays_plain_without_killing_surrounding_highlighting() {
        let st = ResolvedScriptTheme::from_addon(&rustudio_addons::ScriptTheme::base_dark());
        let kw_color = st.style_for(Tok::Keyword).color;
        let plain_color = st.style_for(Tok::Plain).color;

        // Single minified >4 KiB line still collapses to 1 plain LayoutSection.
        let minified = format!("local t = {{{}}}", "1,".repeat(3000));
        assert!(minified.len() > MAX_HIGHLIGHT_LINE_BYTES);
        let job_min = highlight_with_theme_and_swatches(
            &minified,
            &[],
            None,
            &[],
            None,
            &[],
            0.0,
            FontId::monospace(13.0),
            &st,
        );
        assert_eq!(job_min.sections.len(), 1);
        assert_eq!(job_min.text, minified);

        // A >5 KiB data line sandwiched between normal lines: normal lines above and below stay highlighted!
        let giant_line = format!("local blob = \"{}\"\n", "A".repeat(5200));
        assert!(giant_line.len() > 5 * 1024);
        let src = format!("local above = 1\n{giant_line}local below = 2\n");
        let job = highlight_with_theme_and_swatches(
            &src,
            &[],
            None,
            &[],
            None,
            &[],
            0.0,
            FontId::monospace(13.0),
            &st,
        );
        assert_eq!(job.text, src);

        let above_sec = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 == 0)
            .expect("section for `local` above");
        assert_eq!(&job.text[above_sec.byte_range.start.0..above_sec.byte_range.end.0], "local");
        assert_eq!(above_sec.format.color, kw_color);

        let giant_start = "local above = 1\n".len();
        let giant_sec = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 <= giant_start && giant_start < s.byte_range.end.0)
            .expect("section covering giant line");
        assert_eq!(giant_sec.format.color, plain_color);

        let below_start = giant_start + giant_line.len();
        let below_sec = job
            .sections
            .iter()
            .find(|s| s.byte_range.start.0 == below_start)
            .expect("section for `local` below");
        assert_eq!(&job.text[below_sec.byte_range.start.0..below_sec.byte_range.end.0], "local");
        assert_eq!(below_sec.format.color, kw_color);
    }

    #[test]
    fn vim_mode_consumes_insert_command_before_text_edit() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx, None, None, None, crate::app::Harness::test_empty(), false,
        );
        let registry = rustudio_addons::AddonRegistry::discover(
            &rustudio_addons::DiscoveryConfig::builtins_only(),
        );
        let vim = registry.find_addon(rustudio_addons::VIM_MODE_ADDON_ID).unwrap();
        let (caps, _) = vim.manifest.permissions.parse_capabilities();
        app.ed.ui.addon_host.activate_addon_direct(vim, caps).unwrap();
        let doc = &mut app.ed.game.doc;
        let ws = doc.find_child(doc.dom.root_ref(), "Workspace").unwrap();
        let script = doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Script").with_property("Source", ""),
        );
        let frame = |app: &mut crate::app::RustudioApp, events| {
            let input = egui::RawInput { events, ..Default::default() };
            let mut output = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default().show(ui, |ui| app.ed.script_tab_ui(ui, script));
            });
            output.textures_delta.clear();
        };
        frame(&mut app, vec![]);
        ctx.memory_mut(|m| m.request_focus(egui::Id::new(("script_text", script))));
        let press = |key| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut app, vec![press(egui::Key::I), egui::Event::Text("i".into())]);
        assert_eq!(app.ed.scripts.bufs[&script].text, "");
        frame(&mut app, vec![egui::Event::Text("1".into())]);
        assert_eq!(app.ed.scripts.bufs[&script].text, "1");
        frame(&mut app, vec![press(egui::Key::Escape)]);
        assert_eq!(app.ed.ui.addon_host.editor_status_badge().unwrap().text, "NORMAL");
    }

    #[test]
    fn font_atlas_rebuild_invalidates_cached_script_galleys() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ws = app
            .ed
            .game
            .doc
            .find_child(app.ed.game.doc.dom.root_ref(), "Workspace")
            .expect("Workspace");
        let script = app.ed.game.doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("AtlasTest")
                .with_property("Source", "local x = 1\nprint(x)\n"),
        );

        let draw_frame = |app: &mut crate::app::RustudioApp| {
            let mut full = ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    app.ed.script_tab_ui(ui, script);
                });
            });
            full.textures_delta.clear();
        };

        // Let first-frame font discovery settle before measuring cache reuse.
        draw_frame(&mut app);
        draw_frame(&mut app);
        let (galley_k1, galley_1) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_galley.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_galley populated");
        let (gutter_k1, gutter_1) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_gutter.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_gutter populated");

        // Second unchanged frame reuses both cached galleys.
        draw_frame(&mut app);
        let (galley_k2, galley_2) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_galley.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_galley still populated");
        let (gutter_k2, gutter_2) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_gutter.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_gutter still populated");
        assert_eq!(galley_k1, galley_k2);
        assert!(Arc::ptr_eq(&galley_1, &galley_2));
        assert_eq!(gutter_k1, gutter_k2);
        assert!(Arc::ptr_eq(&gutter_1, &gutter_2));

        // Adding a font rebuilds egui's font atlas (bumping font_atlas_generation);
        // both script galley caches must miss and re-layout against the new atlas.
        let base = ctx.fonts(|f| f.definitions().font_data.values().next().unwrap().clone());
        ctx.add_font(egui::epaint::text::FontInsert::new(
            "test:script_atlas_rebuild",
            (*base).clone(),
            vec![egui::epaint::text::InsertFontFamily {
                family: egui::FontFamily::Name("test:script_atlas_rebuild".into()),
                priority: egui::epaint::text::FontPriority::Highest,
            }],
        ));

        draw_frame(&mut app);
        let (galley_k3, galley_3) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_galley.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_galley rebuilt");
        let (gutter_k3, gutter_3) = app
            .ed
            .scripts
            .bufs
            .get(&script)
            .and_then(|b| b.cached_gutter.as_ref())
            .map(|(k, g)| (*k, Arc::clone(g)))
            .expect("cached_gutter rebuilt");
        assert_ne!(
            galley_k1, galley_k3,
            "rebuilding the font atlas must invalidate cached_galley key"
        );
        assert!(
            !Arc::ptr_eq(&galley_1, &galley_3),
            "rebuilding the font atlas must replace cached_galley with freshly laid-out UVs"
        );
        assert_ne!(
            gutter_k1, gutter_k3,
            "rebuilding the font atlas must invalidate cached_gutter key"
        );
        assert!(
            !Arc::ptr_eq(&gutter_1, &gutter_3),
            "rebuilding the font atlas must replace cached_gutter with freshly laid-out UVs"
        );
    }

    #[test]
    fn word_char_range_selects_identifier_for_touch_long_press() {
        let src = "local mybaseplate = game.workspace.baseplate\n";
        let r = word_char_range_at(src, 10); // inside `mybaseplate`
        let lo = r.primary.index.0.min(r.secondary.index.0);
        let hi = r.primary.index.0.max(r.secondary.index.0);
        let picked: String = src.chars().skip(lo).take(hi - lo).collect();
        assert_eq!(picked, "mybaseplate");

        // End of line selects the word just before the newline.
        let eol = word_char_range_at(src, src.chars().count() - 1);
        let lo2 = eol.primary.index.0.min(eol.secondary.index.0);
        let hi2 = eol.primary.index.0.max(eol.secondary.index.0);
        let picked2: String = src.chars().skip(lo2).take(hi2 - lo2).collect();
        assert_eq!(picked2, "baseplate");
    }

    #[test]
    fn autocomplete_anchor_clamps_above_portrait_bottom_toolbar() {
        let screen = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(400.0, 840.0));
        let ime_h = 300.0;
        // Portrait script editor ends 34dp above the IME (at y = 500) to leave room
        // for the bottom-docked script toolbar.
        let editor_bottom = 500.0;
        let caret = egui::Rect::from_min_max(egui::pos2(40.0, 440.0), egui::pos2(42.0, 456.0));
        // A 3-row popup (~72dp tall) below y=456 would reach 530 > editor_bottom (500),
        // even though 530 <= screen.bottom() - ime_h - 4 (536). It must flip above the caret.
        let anchored = clamp_autocomplete_anchor(caret, screen, editor_bottom, ime_h, 1.0, 3);
        assert!(
            anchored.bottom() < caret.top(),
            "expected autocomplete to flip above caret so it never covers the bottom toolbar; got {anchored:?}"
        );
    }

    #[test]
    fn touch_select_scroll_supports_second_finger_and_ratchet_scrolling() {
        let code_rect = egui::Rect::from_min_max(egui::pos2(20.0, 40.0), egui::pos2(400.0, 340.0));
        let canvas_rect = egui::Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(416.0, 340.0));
        let mut st = TouchSelectScrollState::default();

        // Finger 1 starts selecting inside code_rect.
        let (d0, sel0) = st.update(
            &[(egui::TouchId(1), egui::TouchPhase::Start, egui::pos2(80.0, 120.0))],
            true,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d0, egui::Vec2::ZERO);
        assert_eq!(sel0, Some(egui::pos2(80.0, 120.0)));

        // Finger 2 touches down and drags upward by 45dp while Finger 1 stays held.
        let (d1, sel1) = st.update(
            &[
                (egui::TouchId(2), egui::TouchPhase::Start, egui::pos2(300.0, 260.0)),
                (egui::TouchId(2), egui::TouchPhase::Move, egui::pos2(300.0, 215.0)),
            ],
            true,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d1, egui::vec2(0.0, -45.0));
        assert_eq!(sel1, Some(egui::pos2(80.0, 120.0)));

        // Finger 2 lifts while Finger 1 stays selecting and moves slightly.
        let (d2, sel2) = st.update(
            &[
                (egui::TouchId(2), egui::TouchPhase::End, egui::pos2(300.0, 215.0)),
                (egui::TouchId(1), egui::TouchPhase::Move, egui::pos2(95.0, 150.0)),
            ],
            true,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d2, egui::Vec2::ZERO);
        assert_eq!(sel2, Some(egui::pos2(95.0, 150.0)));

        // Ratchet scroll: new Finger 3 touches down and scrolls again while Finger 1 stays held.
        let (d3, sel3) = st.update(
            &[
                (egui::TouchId(3), egui::TouchPhase::Start, egui::pos2(320.0, 280.0)),
                (egui::TouchId(3), egui::TouchPhase::Move, egui::pos2(310.0, 220.0)),
            ],
            true,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d3, egui::vec2(-10.0, -60.0));
        assert_eq!(sel3, Some(egui::pos2(95.0, 150.0)));

        // Finger 1 lifts first; Finger 3 continues scrolling without an active select finger.
        let (d4, sel4) = st.update(
            &[
                (egui::TouchId(1), egui::TouchPhase::End, egui::pos2(95.0, 150.0)),
                (egui::TouchId(3), egui::TouchPhase::Move, egui::pos2(310.0, 200.0)),
            ],
            true,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d4, egui::vec2(0.0, -20.0));
        assert_eq!(sel4, None);

        // Finger 3 lifts -> both fingers cleared.
        let (d5, sel5) = st.update(
            &[(egui::TouchId(3), egui::TouchPhase::End, egui::pos2(310.0, 200.0))],
            false,
            code_rect,
            canvas_rect,
            |_| false,
        );
        assert_eq!(d5, egui::Vec2::ZERO);
        assert_eq!(sel5, None);
    }

    #[test]
    fn disabling_script_touch_select_preserves_selection_and_focus() {
        let ctx = egui::Context::default();
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ws = app
            .ed
            .game
            .doc
            .find_child(app.ed.game.doc.dom.root_ref(), "Workspace")
            .expect("Workspace");
        let script = app.ed.game.doc.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("SelectTest")
                .with_property("Source", "local a = 1\nlocal b = 2\nlocal c = 3\n"),
        );
        app.ed.mobile_ui.open_scripts = vec![script];
        app.ed.mobile_ui.active_script = Some(script);
        app.ed.mobile_ui.script_touch_select = true;

        let editor_id = egui::Id::new(("script_text", script));

        // Seed an active selection in TextEditState and focus the script editor.
        let mut st = egui::TextEdit::load_state(&ctx, editor_id).unwrap_or_default();
        let expected_range = egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(11),
        );
        st.cursor.set_char_range(Some(expected_range));
        st.store(&ctx, editor_id);
        ctx.memory_mut(|m| m.request_focus(editor_id));

        // Frame 1: draw in Select Mode, simulating a click on the top-right toggle
        // that turns `script_touch_select` off while preserving focus.
        let mut raw = egui::RawInput::default();
        raw.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(840.0, 390.0)));
        raw.events.push(egui::Event::PointerMoved(egui::pos2(760.0, 14.0)));
        raw.events.push(egui::Event::PointerButton {
            pos: egui::pos2(760.0, 14.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        let mut out1 = ctx.run_ui(raw, |ui| {
            app.ed.mobile_ui.script_touch_select = false;
            app.ed.mobile_ui.script_ime_suppressed = true;
            egui::CentralPanel::default().show(ui, |ui| {
                app.ed.script_tab_ui(ui, script);
            });
            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
        });
        out1.textures_delta.clear();

        // Frame 2: verify selection range AND focus are still intact and IME stays suppressed.
        let mut raw2 = egui::RawInput::default();
        raw2.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(840.0, 390.0)));
        let mut out2 = ctx.run_ui(raw2, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                app.ed.script_tab_ui(ui, script);
            });
        });
        out2.textures_delta.clear();
        assert!(
            ctx.memory(|m| m.has_focus(editor_id)),
            "disabling Text Select mode must keep editor focus so selection stays visible"
        );
        assert!(
            app.ed.script_has_selection(&ctx, script),
            "disabling Text Select mode must preserve the selected range"
        );
        let kept = egui::TextEdit::load_state(&ctx, editor_id)
            .and_then(|s| s.cursor.char_range())
            .expect("cursor range present");
        let lo = kept.primary.index.0.min(kept.secondary.index.0);
        let hi = kept.primary.index.0.max(kept.secondary.index.0);
        assert_eq!((lo, hi), (0, 11));
        assert!(
            out2.platform_output.ime.is_none(),
            "disabling Text Select mode when keyboard was hidden must not pop up IME"
        );
    }
}
