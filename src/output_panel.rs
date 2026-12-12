//! The Output panel, as Studio's (checks/ui/studio/output*.png, the Studio
//! an offline Studio runs): a toolbar with "All Messages", "All Contexts", a Filter
//! field, the clear button and a "⋯" menu (Show Timestamp off, Show Context
//! off, Show Source on, Studio's defaults), then monospace lines:
//!
//!   [bar] [HH:MM:SS.mmm  ]message - Script:line
//!
//! Colours as Studio picks them (, see
//! docs/MECHANICS.md): a table of theme colours indexed by message type — Log
//! MainText (188, 190, 200), Information InfoText (143, 180, 255), Warning
//! WarningText (245, 118, 48), Error ErrorText (231, 87, 80), System
//! SensitiveText (223, 106, 247) — with types above Information DemiBold
//! (Builder Mono has no semi-bold face: Bold). The context bar
//! is one &nbsp; on #00CC67 (server) or #349AD5 (client),
//! then one more &nbsp;; lines 15 px apart. Log lines keep rustudio's
//! stored form ("[Server] msg  —  Path.To.Script:12", which the harnesses
//! read); this only draws them.

use std::collections::HashSet;

use egui::{Color32, FontId, RichText, Sense, Vec2};

use crate::app::{Editor, Level, LogLine};
use rustudio_engine::runtime::{error_origin, STACK_MARK};
use rustudio_engine::theme;

pub const PRINT: Color32 = Color32::from_rgb(188, 190, 200);
pub const WARN: Color32 = Color32::from_rgb(245, 118, 48);
pub const ERROR: Color32 = Color32::from_rgb(231, 87, 80);
pub const INFO: Color32 = Color32::from_rgb(143, 180, 255);
pub const SYSTEM: Color32 = Color32::from_rgb(223, 106, 247);
pub const SERVER_BAR: Color32 = Color32::from_rgb(0, 204, 103);
pub const CLIENT_BAR: Color32 = Color32::from_rgb(52, 154, 213);
const LINE_H: f32 = 15.0;

/// Studio Settings > Output > Output Font: its size (10 pt = 13 px, with
/// LINE_H rows), and the row height that goes with it.
fn mono_px() -> f32 {
    crate::studio_settings::font_px("Studio", "Output Font")
}

pub(crate) fn line_h() -> f32 {
    (LINE_H * mono_px() / 13.0).round()
}

fn mono_font() -> FontId {
    FontId::monospace(mono_px())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Print,
    Info,
    Warn,
    Error,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Context {
    None,
    Server,
    Client,
}

/// One stored line taken apart the way Studio shows it.
pub struct Shown<'a> {
    pub kind: Kind,
    pub context: Context,
    pub message: &'a str,
    /// "Script:line" (the last part of the source path), when there is one.
    pub source: Option<String>,
}

fn short_loc(loc: &str) -> String {
    // "Players.Player.PlayerScripts.Client.MapPreload:30" → "MapPreload:30"
    let (path, line) = match loc.rsplit_once(':') {
        Some((p, n)) if n.chars().all(|c| c.is_ascii_digit()) => (p, Some(n)),
        _ => (loc, None),
    };
    let short = path.rsplit('.').next().unwrap_or(path);
    match line {
        Some(n) => format!("{short}:{n}"),
        None => short.to_string(),
    }
}

/// Matches a multi-client tag prefix like `"[Player1] "` and returns the rest.
fn strip_player_tag(t: &str) -> Option<&str> {
    let after = t.strip_prefix("[Player")?;
    let end = after.find("] ")?;
    let digits = &after[..end];
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(&after[end + 2..])
    } else {
        None
    }
}

/// Extracts the full script DataModel path and optional 1-based line number
/// from a stored Output log line (for clickable jump-to-script).
pub fn parse_script_location(l: &LogLine) -> Option<(String, Option<u32>)> {
    let mut t = l.text.as_str();
    if let Some(rest) = t
        .strip_prefix("[Server] ")
        .or_else(|| t.strip_prefix("[Client] "))
        .or_else(|| strip_player_tag(t))
    {
        t = rest;
    }
    if let Some(rest) = t.strip_prefix(STACK_MARK) {
        t = rest;
    }
    if let Some((_, loc)) = t.rsplit_once("  —  ") {
        let loc = loc.trim();
        if let Some((path, num)) = loc.rsplit_once(':') {
            if let Ok(line) = num.parse::<u32>() {
                if !path.is_empty() {
                    return Some((path.to_string(), Some(line)));
                }
            }
        }
        if !loc.is_empty() {
            return Some((loc.to_string(), None));
        }
    }
    if let Some((path, line)) = error_origin(t) {
        return Some((path.to_string(), Some(line as u32)));
    }
    if let Some(rest) = t.strip_prefix("Script '") {
        if let Some((path, tail)) = rest.split_once('\'') {
            let line = tail
                .split("Line ")
                .nth(1)
                .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
                .and_then(|n| n.parse::<u32>().ok());
            if !path.is_empty() {
                return Some((path.to_string(), line));
            }
        }
    }
    None
}

pub fn parse(l: &LogLine) -> Shown<'_> {
    let mut t = l.text.as_str();
    let context = if let Some(rest) = t.strip_prefix("[Server] ") {
        t = rest;
        Context::Server
    } else if let Some(rest) = t.strip_prefix("[Client] ") {
        t = rest;
        Context::Client
    } else if strip_player_tag(t).is_some() {
        // Keep "[Player1] " visible in multi-client Output while giving it the
        // Client context bar and Client filter behavior.
        Context::Client
    } else {
        Context::None
    };
    // Stack lines: blue, without the context bar (as Studio draws them).
    let (t, stack) = match t.strip_prefix(STACK_MARK) {
        Some(rest) => (rest, true),
        None => (t, false),
    };
    let (message, source) = match t.rsplit_once("  —  ") {
        Some((m, loc)) => (m, Some(short_loc(loc))),
        // An error names its script in front: "Full.Name:3: boom - Name:3".
        None if l.level == Level::Error => (t, error_origin(t).map(|(p, n)| short_loc(&format!("{p}:{n}")))),
        None => (t, None),
    };
    if stack {
        return Shown { kind: Kind::Info, context: Context::None, message, source };
    }
    // Script output (from a side, or with a source) prints in the normal
    // colour; rustudio's own lines are Studio's blue info lines; publish /
    // save / system lines are Studio's purple System lines (MESSAGE_SYSTEM).
    let kind = match l.level {
        Level::Warn => Kind::Warn,
        Level::Error => Kind::Error,
        Level::System => Kind::System,
        Level::Info if context != Context::None || source.is_some() => Kind::Print,
        Level::Info => Kind::Info,
    };
    Shown { kind, context, message, source }
}

/// The run of same-kind characters (word chars, spaces, or one other mark)
/// around `c` on line `c.0`.
fn word_at(text: &str, c: TextPos) -> (TextPos, TextPos) {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return (c, c);
    }
    let class = |ch: char| {
        if ch.is_alphanumeric() || ch == '_' {
            0
        } else if ch == '\n' {
            3
        } else if ch.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut at = c.1.min(chars.len() - 1);
    // Past the end of a line: the word just before it.
    if class(chars[at]) == 3 && at > 0 && class(chars[at - 1]) != 3 {
        at -= 1;
    }
    let k = class(chars[at]);
    if k >= 2 {
        return ((c.0, at), (c.0, at + 1));
    }
    let mut a = at;
    while a > 0 && class(chars[a - 1]) == k {
        a -= 1;
    }
    let mut b = at + 1;
    while b < chars.len() && class(chars[b]) == k {
        b += 1;
    }
    ((c.0, a), (c.0, b))
}

/// The line of a (maybe multi-line) message around `c`, its break included
/// when one follows.
fn line_at(text: &str, c: TextPos) -> (TextPos, TextPos) {
    let mut start = 0;
    for seg in text.split('\n') {
        let end = start + seg.chars().count();
        if c.1 <= end {
            let n = text.chars().count();
            return ((c.0, start), (c.0, (end + 1).min(n)));
        }
        start = end + 1;
    }
    ((c.0, 0), (c.0, text.chars().count()))
}

fn is_default_studio_dark() -> bool {
    theme::is_dark()
        && theme::panel() == theme::defaults::PANEL
        && theme::accent() == theme::defaults::ACCENT
        && theme::select() == theme::defaults::SELECT
        && theme::info() == theme::defaults::INFO
        && theme::warn() == theme::defaults::WARN
        && theme::error() == theme::defaults::ERROR
}

fn print_color() -> Color32 {
    if is_default_studio_dark() {
        PRINT
    } else {
        theme::text()
    }
}

pub fn kind_color(k: Kind) -> Color32 {
    if is_default_studio_dark() {
        return match k {
            Kind::Print => PRINT,
            Kind::Info => INFO,
            Kind::Warn => WARN,
            Kind::Error => ERROR,
            Kind::System => SYSTEM,
        };
    }
    if theme::is_dark() {
        return match k {
            Kind::Print => print_color(),
            Kind::Info => theme::info(),
            Kind::Warn => theme::warn(),
            Kind::Error => theme::error(),
            Kind::System => SYSTEM,
        };
    }
    match k {
        Kind::Print => theme::text(),
        Kind::Info => theme::info(),
        Kind::Warn => theme::warn(),
        Kind::Error => theme::error(),
        Kind::System => Color32::from_rgb(154, 48, 178),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MessageFilter {
    All,
    Output,
    Info,
    Warnings,
    Errors,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContextFilter {
    All,
    Server,
    Client,
}

/// A place in the output: (log line index, char in the line as shown).
pub type TextPos = (usize, usize);

/// Text selected across Output lines, as a text editor's: the whole log is
/// one selectable text (click / double / triple + drag, Ctrl+A, Ctrl+C).
#[derive(Default)]
pub struct OutputSelection {
    /// Where the selection started and where it ends now (either order).
    pub anchor: TextPos,
    pub head: TextPos,
    /// Mouse held after a press in the panel: 1 chars, 2 words, 3 lines,
    /// with the word / line first picked.
    drag: Option<(u8, TextPos, TextPos)>,
    /// Quick presses near one spot: time, place, count (1..=3).
    press: Option<(f64, egui::Pos2, u8)>,
}

pub struct OutputState {
    pub messages: MessageFilter,
    pub contexts: ContextFilter,
    pub filter: String,
    pub show_timestamp: bool,
    pub show_context: bool,
    pub show_source: bool,
    pub wrap_text: bool,
    /// On touch/mobile UI, enables drag-to-select text in the Output log
    /// instead of drag-to-scroll.
    pub touch_select: bool,
    /// Last rendered screen rect of the Output log viewport (used by `TouchScroll`
    /// so drag-to-select bypasses touch scrolling inside Output).
    pub last_log_rect: Option<egui::Rect>,
    pub sel: OutputSelection,
    rows: OutputRows,
    pub(crate) log_generation: u64,
    /// Monotonic count of drained log lines since last clear, used to key
    /// collapsible download groups stably across appends and drains.
    log_base: u64,
    /// Collapsible download groups explicitly expanded by the user (keyed by
    /// the first entry's monotonic log ID `log_base + log_idx`).
    expanded_groups: HashSet<u64>,
    /// Download groups auto-expanded by a search filter that the user then
    /// manually collapsed; cleared whenever the filter text changes.
    filter_collapsed_groups: HashSet<u64>,
    /// Bumped whenever group expansion state changes.
    expand_gen: u64,
    /// Pending jump-to-script triggered by clicking an error/source line.
    pub pending_open_script: Option<(String, Option<u32>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AssetDownloadKind {
    Downloaded,
    Downloading,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DisplayRow {
    /// A single visible log line (either normal or an indented child inside an
    /// expanded asset-download group).
    Line {
        log_idx: usize,
        indent: bool,
    },
    /// A collapsible header summarizing a consecutive run of `>= 2` visible
    /// asset-download log entries.
    DownloadGroup {
        key: u64,
        shown_start: usize,
        shown_end: usize,
        downloaded: usize,
        downloading: usize,
        expanded: bool,
        auto_expanded_by_filter: bool,
    },
}

#[derive(Default)]
struct OutputRows {
    filter: Option<(MessageFilter, ContextFilter, String)>,
    indexed: usize,
    shown: Vec<usize>,
    display: Vec<DisplayRow>,
    tops: Vec<f32>,
    height: f32,
    row_height: f32,
    /// Active wrap width when `wrap_text` is enabled, else `None`.
    wrap_width: Option<f32>,
    /// Line-format flags that affect rendered width when wrapping.
    line_opts: (bool, bool, bool),
    pixels_per_point: f32,
    expand_gen: u64,
    /// Cached trailing asset-download run `(shown_start, display_start)` for
    /// O(1) incremental appends as assets stream in.
    trailing_download_run: Option<(usize, usize)>,
    /// The widest line drawn so far (the content's width when not wrapping:
    /// long lines scroll sideways, as Studio's Output does).
    width: f32,
}

impl OutputRows {
    fn clear(&mut self) {
        self.indexed = 0;
        self.shown.clear();
        self.clear_display();
    }

    fn clear_display(&mut self) {
        self.display.clear();
        self.tops.clear();
        self.height = 0.0;
        self.width = 0.0;
        self.trailing_download_run = None;
    }
}

impl OutputState {
    /// The log dropped its first `n` lines: keep the selection on its text.
    pub fn log_drained(&mut self, n: usize) {
        self.rows.clear();
        self.log_generation = self.log_generation.wrapping_add(1);
        self.log_base = self.log_base.saturating_add(n as u64);
        self.expanded_groups.retain(|&k| k >= self.log_base);
        self.filter_collapsed_groups.retain(|&k| k >= self.log_base);
        let s = &mut self.sel;
        let shift = |p: &mut TextPos| *p = if p.0 >= n { (p.0 - n, p.1) } else { (0, 0) };
        shift(&mut s.anchor);
        shift(&mut s.head);
        s.drag = None;
    }
    pub fn log_cleared(&mut self) {
        self.rows.clear();
        self.log_generation = self.log_generation.wrapping_add(1);
        self.log_base = 0;
        self.expanded_groups.clear();
        self.filter_collapsed_groups.clear();
        let s = &mut self.sel;
        s.anchor = (0, 0);
        s.head = (0, 0);
        s.drag = None;
    }

    fn group_expansion_state(
        &self,
        key: u64,
        filter_lower: &str,
        downloaded: usize,
        downloading: usize,
    ) -> (bool, bool) {
        let auto_expanded = !filter_lower.is_empty()
            && !group_summary(downloaded, downloading).to_lowercase().contains(filter_lower);
        let expanded = if auto_expanded {
            !self.filter_collapsed_groups.contains(&key)
        } else {
            self.expanded_groups.contains(&key)
        };
        (expanded, auto_expanded)
    }

    fn toggle_group(&mut self, key: u64, auto_expanded_by_filter: bool) {
        let set = if auto_expanded_by_filter {
            &mut self.filter_collapsed_groups
        } else {
            &mut self.expanded_groups
        };
        if !set.remove(&key) {
            set.insert(key);
        }
        self.expand_gen = self.expand_gen.wrapping_add(1);
    }

    pub fn has_selection(&self) -> bool {
        self.sel.anchor != self.sel.head
    }

    pub fn selected_text(&self, log: &[LogLine]) -> Option<String> {
        let (lo, hi) = if self.sel.anchor <= self.sel.head {
            (self.sel.anchor, self.sel.head)
        } else {
            (self.sel.head, self.sel.anchor)
        };
        if lo == hi {
            return None;
        }
        let mut out = String::new();
        for &i in self.rows.shown.iter().filter(|&&i| i >= lo.0 && i <= hi.0) {
            let Some(l) = log.get(i) else { continue };
            let t = line_job(self, l, &parse(l)).text;
            let n = t.chars().count();
            let a = if i == lo.0 { lo.1.min(n) } else { 0 };
            let b = if i == hi.0 { hi.1.min(n) } else { n };
            if !out.is_empty() || i > lo.0 {
                out.push('\n');
            }
            out.extend(t.chars().skip(a).take(b.saturating_sub(a)));
        }
        let text = out.trim_start_matches('\n').to_string();
        (!text.is_empty()).then_some(text)
    }
}

impl Default for OutputState {
    fn default() -> Self {
        OutputState {
            messages: MessageFilter::All,
            contexts: ContextFilter::All,
            filter: String::new(),
            show_timestamp: false,
            show_context: false,
            show_source: true,
            wrap_text: true,
            touch_select: false,
            last_log_rect: None,
            sel: OutputSelection::default(),
            rows: OutputRows::default(),
            log_generation: 0,
            log_base: 0,
            expanded_groups: HashSet::new(),
            filter_collapsed_groups: HashSet::new(),
            expand_gen: 0,
            pending_open_script: None,
        }
    }
}

fn asset_download_kind(s: &Shown) -> Option<AssetDownloadKind> {
    if s.kind != Kind::Info || s.context != Context::None || s.source.is_some() {
        return None;
    }
    if s.message.starts_with("Downloaded asset ") {
        Some(AssetDownloadKind::Downloaded)
    } else if s.message.starts_with("Downloading asset ")
        && !s.message.starts_with("Downloading asset failed")
    {
        Some(AssetDownloadKind::Downloading)
    } else {
        None
    }
}

fn group_summary(downloaded: usize, downloading: usize) -> String {
    let total = downloaded + downloading;
    if downloading == 0 {
        format!("Downloaded {total} assets")
    } else if downloaded == 0 {
        format!("Downloading {total} assets")
    } else {
        format!("Downloaded {downloaded}, downloading {downloading} assets")
    }
}

/// The collapsible header row for a run of consecutive asset download lines.
fn group_header_job(
    st: &OutputState,
    first: &LogLine,
    last: &LogLine,
    downloaded: usize,
    downloading: usize,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mono = mono_font();
    let plain = |c: Color32| egui::TextFormat {
        font_id: mono.clone(),
        color: c,
        line_height: Some(line_h()),
        ..Default::default()
    };
    if st.show_timestamp {
        let ts = if first.at == last.at || last.at.is_empty() {
            format!("{}  ", first.at)
        } else if first.at.is_empty() {
            format!("{}  ", last.at)
        } else {
            format!("{} - {}  ", first.at, last.at)
        };
        job.append(&ts, 0.0, plain(print_color()));
    }
    job.append(&group_summary(downloaded, downloading), 0.0, plain(kind_color(Kind::Info)));
    job
}

fn wanted(st: &OutputState, filter: &str, s: &Shown, l: &LogLine) -> bool {
    let kind_ok = match st.messages {
        MessageFilter::All => true,
        MessageFilter::Output => s.kind == Kind::Print,
        MessageFilter::Info => s.kind == Kind::Info,
        MessageFilter::Warnings => s.kind == Kind::Warn,
        MessageFilter::Errors => s.kind == Kind::Error,
        MessageFilter::System => s.kind == Kind::System,
    };
    let ctx_ok = match st.contexts {
        ContextFilter::All => true,
        ContextFilter::Server => s.context == Context::Server,
        ContextFilter::Client => s.context == Context::Client,
    };
    let text_ok = filter.is_empty() || l.text.to_lowercase().contains(filter);
    kind_ok && ctx_ok && text_ok
}

/// The line as one LayoutJob in Studio's colours (bold for warnings / errors / system).
pub fn line_job(st: &OutputState, l: &LogLine, s: &Shown) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mono = mono_font();
    let plain = |c: Color32| egui::TextFormat { font_id: mono.clone(), color: c, line_height: Some(line_h()), ..Default::default() };
    let pr = print_color();
    if st.show_timestamp {
        job.append(&format!("{}  ", l.at), 0.0, plain(pr));
    }
    if st.show_context && s.context != Context::None {
        let c = if s.context == Context::Server { "Server" } else { "Client" };
        job.append(&format!("{c} - "), 0.0, plain(pr));
    }
    let mut fmt = plain(kind_color(s.kind));
    if matches!(s.kind, Kind::Warn | Kind::Error | Kind::System) {
        // (Studio draws types above Information DemiBold; egui's
        // monospace has no semi-bold face, so a heavier look comes from the
        // "mono-bold" family when it is installed)
        fmt.font_id = FontId::new(mono_px(), egui::FontFamily::Name("mono-bold".into()));
    }
    job.append(s.message, 0.0, fmt);
    if st.show_source {
        if let Some(src) = &s.source {
            job.append(&format!(" - {src}"), 0.0, plain(pr));
        }
    }
    job
}

const MESSAGES: [(MessageFilter, &str); 6] = [
    (MessageFilter::All, "All Messages"),
    (MessageFilter::Output, "Output"),
    (MessageFilter::Info, "Info"),
    (MessageFilter::Warnings, "Warnings"),
    (MessageFilter::Errors, "Errors"),
    (MessageFilter::System, "System"),
];
const CONTEXTS: [(ContextFilter, &str); 3] = [
    (ContextFilter::All, "All Contexts"),
    (ContextFilter::Server, "Server"),
    (ContextFilter::Client, "Client"),
];

fn choices<T: Copy + PartialEq>(ui: &mut egui::Ui, value: &mut T, options: &[(T, &str)]) {
    for &(item, label) in options {
        ui.selectable_value(value, item, label);
    }
}

fn output_icon(ui: &mut egui::Ui, icon: &str, label: &str, selected: bool) -> egui::Response {
    let size = Vec2::new(28.0, ui.spacing().interact_size.y);
    let button = ui
        .add_sized(size, egui::Button::new("").selected(selected))
        .on_hover_text(label);
    let rect = egui::Rect::from_center_size(button.rect.center(), Vec2::splat(17.0));
    rustudio_engine::ti::paint(
        ui.painter(),
        rect,
        icon,
        if selected {
            theme::selection_text()
        } else {
            theme::text()
        },
    );
    button
}

#[derive(Default)]
enum OutputAction {
    #[default]
    None,
    Clear,
    Copy,
}

impl OutputState {
    fn search(&mut self, ui: &mut egui::Ui, width: f32) {
        ui.add(
            egui::TextEdit::singleline(&mut self.filter)
                .id(egui::Id::new("output_filter_edit"))
                .hint_text("Filter...")
                .desired_width(width),
        );
    }

    fn filters(&mut self, ui: &mut egui::Ui, search: bool) {
        ui.set_min_width(150.0);
        if search {
            self.search(ui, 160.0);
        }
        choices(ui, &mut self.messages, &MESSAGES);
        ui.separator();
        choices(ui, &mut self.contexts, &CONTEXTS);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, touch: bool) -> OutputAction {
        let mut action = OutputAction::None;
        ui.horizontal(|ui| {
            let w = ui.available_width();
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().interact_size.y = if touch { 28.0 } else { 21.0 };
            // Reserve a readable search field. Each extra action needs 28 points and a gap.
            let full = w >= if touch { 440.0 } else { 376.0 };
            let separate_filters = w >= 64.0;
            let inline_search = w >= 150.0;
            let inline_copy = touch && w >= 182.0;
            let inline_clear = w >= if touch { 214.0 } else { 182.0 };
            let inline_select = touch && w >= 246.0;
            let filtered = self.messages != MessageFilter::All
                || self.contexts != ContextFilter::All
                || (!inline_search && !self.filter.is_empty());
            if full {
                let messages = MESSAGES
                    .iter()
                    .find(|(m, _)| *m == self.messages)
                    .unwrap()
                    .1;
                let contexts = CONTEXTS
                    .iter()
                    .find(|(c, _)| *c == self.contexts)
                    .unwrap()
                    .1;
                egui::ComboBox::from_id_salt("out_messages")
                    .width(100.0)
                    .selected_text(messages)
                    .show_ui(ui, |ui| choices(ui, &mut self.messages, &MESSAGES));
                egui::ComboBox::from_id_salt("out_contexts")
                    .width(100.0)
                    .selected_text(contexts)
                    .show_ui(ui, |ui| choices(ui, &mut self.contexts, &CONTEXTS));
            } else if separate_filters {
                let filter = output_icon(ui, "filter", "Message and context filters", filtered);
                egui::Popup::menu(&filter)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| self.filters(ui, !inline_search));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let selected = (!separate_filters && filtered)
                    || (touch && !inline_select && self.touch_select);
                let more = output_icon(ui, "settings", "Output Settings", selected);
                let copy_tip = if self.has_selection() {
                    "Copy Selection"
                } else {
                    "Copy All Output"
                };
                egui::Popup::menu(&more)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        if !separate_filters {
                            self.filters(ui, true);
                            ui.separator();
                        }
                        if touch && !inline_select {
                            ui.checkbox(&mut self.touch_select, "Select Text");
                        }
                        if touch && !inline_copy && ui.button(copy_tip).clicked() {
                            action = OutputAction::Copy;
                            ui.close();
                        }
                        if !inline_clear && ui.button("Clear Output").clicked() {
                            action = OutputAction::Clear;
                            ui.close();
                        }
                        ui.checkbox(&mut self.show_timestamp, "Show Timestamp");
                        ui.checkbox(&mut self.show_context, "Show Context");
                        ui.checkbox(&mut self.show_source, "Show Source");
                        ui.checkbox(&mut self.wrap_text, "Wrap Text");
                        let mut clear =
                            crate::studio_settings::flag("Studio", "Clear Output On Start", true);
                        if ui.checkbox(&mut clear, "Clear On Play").changed() {
                            crate::studio_settings::set(
                                "Studio",
                                "Clear Output On Start",
                                crate::studio_settings::Val::Bool(clear),
                            );
                        }
                        if let Some(path) = rustudio_core::diagnostics::path() {
                            if ui.button("Copy Diagnostic Log Path").clicked() {
                                ui.ctx().copy_text(path.display().to_string());
                            }
                        }
                    });
                if inline_clear && output_icon(ui, "trash", "Clear Output", false).clicked() {
                    action = OutputAction::Clear;
                }
                if inline_copy && output_icon(ui, "copy", copy_tip, self.has_selection()).clicked()
                {
                    action = OutputAction::Copy;
                }
                if inline_select
                    && output_icon(ui, "cursor-text", "Drag to select text", self.touch_select)
                        .clicked()
                {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    self.touch_select = !self.touch_select;
                }
                if inline_search {
                    self.search(ui, ui.available_width().min(240.0));
                }
            });
        });
        action
    }
}

impl Editor {
    pub fn output_ui(&mut self, ui: &mut egui::Ui) {
        let _p = rustudio_core::bench::scope("output_build");
        self.ui_rects.insert("output.panel", ui.max_rect());
        self.flush_output_changes();
        let touch = (cfg!(target_os = "android") || rustudio_core::rustudio_settings::touch_device())
            && !rustudio_core::rustudio_settings::mobile_ui();
        match self.output_view.toolbar(ui, touch) {
            OutputAction::Clear => {
                self.game.log.clear();
                self.output_view.log_cleared();
            }
            OutputAction::Copy => {
                let text = self.output_view.selected_text(&self.game.log).unwrap_or_else(|| {
                    self.game.log.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
                });
                if !text.is_empty() {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                    crate::android_bridge::clipboard_set(&text);
                    ui.ctx().copy_text(text);
                }
            }
            OutputAction::None => {}
        }
        self.hud.output_lines = log_view(ui, &mut self.output_view, &self.game.log);
        if let Some((path, line)) = self.output_view.pending_open_script.take() {
            self.open_script_named(&path, line);
        }
        let _ = RichText::new("");
    }
}

struct LayoutMetrics {
    row_height: f32,
    wrap_width: Option<f32>,
    header_wrap_width: Option<f32>,
    child_wrap_width: Option<f32>,
    max_ascii_w: f32,
}

fn measure_line_height(
    ui: &mut egui::Ui,
    st: &OutputState,
    line: &LogLine,
    parsed: &Shown,
    wrap_w: Option<f32>,
    metrics: &LayoutMetrics,
) -> f32 {
    match wrap_w {
        None => metrics.row_height * (line.text.matches('\n').count() + 1) as f32,
        Some(w) => {
            let mut job = line_job(st, line, parsed);
            let single = !job.text.bytes().any(|b| b < 0x20 || b >= 0x80)
                && (job.text.len() as f32) * metrics.max_ascii_w + 1.0 <= w;
            if single {
                metrics.row_height
            } else {
                job.wrap.max_width = w;
                ui.fonts_mut(|f| f.layout_job(job)).size().y.max(metrics.row_height)
            }
        }
    }
}

fn measure_header_height(
    ui: &mut egui::Ui,
    st: &OutputState,
    first: &LogLine,
    last: &LogLine,
    downloaded: usize,
    downloading: usize,
    metrics: &LayoutMetrics,
) -> f32 {
    match metrics.header_wrap_width {
        None => metrics.row_height,
        Some(w) => {
            let mut job = group_header_job(st, first, last, downloaded, downloading);
            let single = !job.text.bytes().any(|b| b < 0x20 || b >= 0x80)
                && (job.text.len() as f32) * metrics.max_ascii_w + 1.0 <= w;
            if single {
                metrics.row_height
            } else {
                job.wrap.max_width = w;
                ui.fonts_mut(|f| f.layout_job(job)).size().y.max(metrics.row_height)
            }
        }
    }
}

/// Incrementally appends `index.shown[shown_idx]` into `index.display` / `index.tops`,
/// collapsing consecutive runs of `>= 2` visible asset-download lines into a single
/// `DisplayRow::DownloadGroup` (plus indented children when expanded).
fn push_display_for_shown(
    ui: &mut egui::Ui,
    st: &OutputState,
    log: &[LogLine],
    index: &mut OutputRows,
    shown_idx: usize,
    filter_lower: &str,
    metrics: &LayoutMetrics,
) {
    let log_idx = index.shown[shown_idx];
    let line = &log[log_idx];
    let parsed = parse(line);
    let Some(dl_kind) = asset_download_kind(&parsed) else {
        index.trailing_download_run = None;
        let h = measure_line_height(ui, st, line, &parsed, metrics.wrap_width, metrics);
        index.display.push(DisplayRow::Line { log_idx, indent: false });
        index.tops.push(index.height);
        index.height += h;
        return;
    };

    let Some((shown_start, display_start)) = index.trailing_download_run else {
        // First download line in a potential run: stays a normal single line.
        let display_start = index.display.len();
        index.trailing_download_run = Some((shown_idx, display_start));
        let h = measure_line_height(ui, st, line, &parsed, metrics.wrap_width, metrics);
        index.display.push(DisplayRow::Line { log_idx, indent: false });
        index.tops.push(index.height);
        index.height += h;
        return;
    };

    let first_log_idx = index.shown[shown_start];
    let key = st.log_base + first_log_idx as u64;
    let shown_end = shown_idx + 1;

    match index.display.get(display_start).cloned() {
        Some(DisplayRow::DownloadGroup {
            mut downloaded,
            mut downloading,
            expanded: was_expanded,
            ..
        }) => {
            match dl_kind {
                AssetDownloadKind::Downloaded => downloaded += 1,
                AssetDownloadKind::Downloading => downloading += 1,
            }
            let (expanded, auto_expanded_by_filter) =
                st.group_expansion_state(key, filter_lower, downloaded, downloading);
            let new_header_h = measure_header_height(
                ui,
                st,
                &log[first_log_idx],
                line,
                downloaded,
                downloading,
                metrics,
            );
            let old_header_h = if display_start + 1 < index.tops.len() {
                index.tops[display_start + 1] - index.tops[display_start]
            } else {
                index.height - index.tops[display_start]
            };

            if was_expanded && expanded && (new_header_h - old_header_h).abs() < 0.01 {
                if let DisplayRow::DownloadGroup {
                    shown_end: se,
                    downloaded: dl,
                    downloading: ding,
                    auto_expanded_by_filter: aef,
                    ..
                } = &mut index.display[display_start]
                {
                    *se = shown_end;
                    *dl = downloaded;
                    *ding = downloading;
                    *aef = auto_expanded_by_filter;
                }
                let ch = measure_line_height(ui, st, line, &parsed, metrics.child_wrap_width, metrics);
                index.display.push(DisplayRow::Line { log_idx, indent: true });
                index.tops.push(index.height);
                index.height += ch;
                return;
            }

            if !was_expanded && !expanded {
                index.height = index.tops[display_start] + new_header_h;
                index.display[display_start] = DisplayRow::DownloadGroup {
                    key,
                    shown_start,
                    shown_end,
                    downloaded,
                    downloading,
                    expanded: false,
                    auto_expanded_by_filter,
                };
                return;
            }

            index.height = index.tops[display_start];
            index.display.truncate(display_start);
            index.tops.truncate(display_start);
            index.display.push(DisplayRow::DownloadGroup {
                key,
                shown_start,
                shown_end,
                downloaded,
                downloading,
                expanded,
                auto_expanded_by_filter,
            });
            index.tops.push(index.height);
            index.height += new_header_h;
            if expanded {
                for &child_log_idx in &index.shown[shown_start..shown_end] {
                    let cl = &log[child_log_idx];
                    let cp = parse(cl);
                    let ch = measure_line_height(ui, st, cl, &cp, metrics.child_wrap_width, metrics);
                    index.display.push(DisplayRow::Line { log_idx: child_log_idx, indent: true });
                    index.tops.push(index.height);
                    index.height += ch;
                }
            }
        }
        _ => {
            // Run just grew from 1 -> 2: replace the single line with a collapsible group.
            let first_kind = asset_download_kind(&parse(&log[first_log_idx]));
            let mut downloaded = 0usize;
            let mut downloading = 0usize;
            for k in [first_kind, Some(dl_kind)] {
                match k {
                    Some(AssetDownloadKind::Downloaded) => downloaded += 1,
                    Some(AssetDownloadKind::Downloading) => downloading += 1,
                    None => {}
                }
            }
            let (expanded, auto_expanded_by_filter) =
                st.group_expansion_state(key, filter_lower, downloaded, downloading);
            let header_h = measure_header_height(
                ui,
                st,
                &log[first_log_idx],
                line,
                downloaded,
                downloading,
                metrics,
            );
            index.height = index.tops[display_start];
            index.display.truncate(display_start);
            index.tops.truncate(display_start);
            index.display.push(DisplayRow::DownloadGroup {
                key,
                shown_start,
                shown_end,
                downloaded,
                downloading,
                expanded,
                auto_expanded_by_filter,
            });
            index.tops.push(index.height);
            index.height += header_h;
            if expanded {
                for &child_log_idx in &index.shown[shown_start..shown_end] {
                    let cl = &log[child_log_idx];
                    let cp = parse(cl);
                    let ch = measure_line_height(ui, st, cl, &cp, metrics.child_wrap_width, metrics);
                    index.display.push(DisplayRow::Line { log_idx: child_log_idx, indent: true });
                    index.tops.push(index.height);
                    index.height += ch;
                }
            }
        }
    }
}

enum DrawnKind {
    Line {
        log_idx: usize,
        pos: egui::Pos2,
        galley: std::sync::Arc<egui::Galley>,
        slot: egui::layers::ShapeIdx,
    },
    Group {
        key: u64,
        first_log_idx: usize,
        last_log_idx: usize,
        last_line_char_len: usize,
        expanded: bool,
        auto_expanded_by_filter: bool,
        pos: egui::Pos2,
        galley: std::sync::Arc<egui::Galley>,
        slot: egui::layers::ShapeIdx,
        rect: egui::Rect,
    },
}

struct DrawnRow {
    top: f32,
    height: f32,
    kind: DrawnKind,
}

/// The lines, drawn and selectable as one text; returns how many were drawn.
pub fn log_view(ui: &mut egui::Ui, st: &mut OutputState, log: &[LogLine]) -> usize {
    let row_height = line_h();
    let mut index = std::mem::take(&mut st.rows);
    let text_of = |st: &OutputState, i: usize| line_job(st, &log[i], &parse(&log[i])).text;
    let id = egui::Id::new("output_text");
    let mut drawn = 0;
    let mut scroll = egui::ScrollArea::new([!st.wrap_text, true])
        .auto_shrink([false, false])
        .stick_to_bottom(true);
    if st.wrap_text {
        scroll = scroll.horizontal_scroll_offset(0.0);
    }
    scroll.show_viewport(ui, |ui, viewport| {
        let space = ui.fonts_mut(|f| f.glyph_width(&mono_font(), ' '));
        let text_indent = if ui.available_width() < 320.0 {
            space + 4.0
        } else {
            2.0 * space + 2.0 * ui.spacing().item_spacing.x
        };
        let caret_size = (11.0 * mono_px() / 13.0).clamp(9.0, 18.0);
        let header_text_offset = caret_size + (space * 0.5).max(3.0);
        let child_text_offset = header_text_offset + space;
        let avail_w = ui.available_width();
        let mut wrap_width = st.wrap_text.then(|| (avail_w - text_indent - space).max(space * 2.0).floor());
        // While the panel is being resized (a button held), keep the last
        // wrap width: re-wrapping a long log at every intermediate width is a
        // full layout pass per frame. It re-wraps once on release.
        if wrap_width.is_some() && index.wrap_width.is_some() && ui.ctx().input(|i| i.pointer.any_down()) {
            wrap_width = index.wrap_width;
        }
        let header_wrap_width = wrap_width.map(|w| (w - header_text_offset).max(space * 2.0).floor());
        let child_wrap_width = wrap_width.map(|w| (w - child_text_offset).max(space * 2.0).floor());
        let line_opts = (st.show_timestamp, st.show_context, st.show_source);
        let pixels_per_point = ui.ctx().pixels_per_point();

        let same_filter = index.filter.as_ref().is_some_and(|(messages, contexts, text)| {
            *messages == st.messages && *contexts == st.contexts && *text == st.filter
        });
        let filter_text_changed = index.filter.as_ref().is_none_or(|(_, _, text)| *text != st.filter);
        if filter_text_changed {
            st.filter_collapsed_groups.clear();
        }
        let same_wrap = index.wrap_width == wrap_width
            && (wrap_width.is_none() || (index.line_opts == line_opts && index.pixels_per_point == pixels_per_point));
        let mut rebuild_display = false;
        if !same_filter || index.indexed > log.len() {
            index.clear();
            index.filter = Some((st.messages, st.contexts, st.filter.clone()));
        } else if !same_wrap || index.row_height != row_height || index.expand_gen != st.expand_gen {
            index.clear_display();
            rebuild_display = true;
        }
        index.row_height = row_height;
        index.wrap_width = wrap_width;
        index.line_opts = line_opts;
        index.pixels_per_point = pixels_per_point;
        index.expand_gen = st.expand_gen;
        if index.tops.len() > index.display.len() {
            index.tops.pop();
        }
        let filter_lower = st.filter.to_lowercase();
        if rebuild_display || index.indexed < log.len() {
            // Appends only inspect new messages. Clearing or draining the log
            // invalidates the index, as do the filters; Output Font, wrap width,
            // group toggles, and (when wrapping) the line prefix/suffix options
            // rebuild only the display rows.
            let max_ascii_w = if wrap_width.is_some() {
                let mono_w = ui.fonts_mut(|f| f.glyph_width(&mono_font(), 'W'));
                let bold_w = ui.fonts_mut(|f| {
                    f.glyph_width(&FontId::new(mono_px(), egui::FontFamily::Name("mono-bold".into())), 'W')
                });
                mono_w.max(bold_w).max(space)
            } else {
                0.0
            };
            let metrics = LayoutMetrics {
                row_height,
                wrap_width,
                header_wrap_width,
                child_wrap_width,
                max_ascii_w,
            };
            if rebuild_display {
                let existing_shown = index.shown.len();
                for shown_idx in 0..existing_shown {
                    push_display_for_shown(ui, st, log, &mut index, shown_idx, &filter_lower, &metrics);
                }
            }
            if index.indexed < log.len() {
                let unfiltered = st.messages == MessageFilter::All
                    && st.contexts == ContextFilter::All
                    && filter_lower.is_empty();
                for (i, line) in log.iter().enumerate().skip(index.indexed) {
                    let parsed = parse(line);
                    if unfiltered || wanted(st, &filter_lower, &parsed, line) {
                        let shown_idx = index.shown.len();
                        index.shown.push(i);
                        push_display_for_shown(ui, st, log, &mut index, shown_idx, &filter_lower, &metrics);
                    }
                }
                index.indexed = log.len();
            }
        }
        index.tops.push(index.height);

        let (shown, display, tops) = (&index.shown, &index.display, &index.tops);
        let mut widest = index.width;
        let total = *tops.last().unwrap_or(&0.0);
        let content_w = if st.wrap_text { avail_w } else { avail_w.max(widest) };
        let (content, _) = ui.allocate_exact_size(Vec2::new(content_w, total), Sense::hover());
        let view = ui.clip_rect();
        st.last_log_rect = Some(view);
        // Under the lines (they only sense hover), above nothing: the
        // scroll bar is added after and stays on top.
        let touch_mode = cfg!(target_os = "android")
            || rustudio_core::rustudio_settings::mobile_ui()
            || rustudio_core::rustudio_settings::touch_device();
        let drag_select = !touch_mode || st.touch_select;
        let log_sense = if drag_select {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        let resp = ui.interact(view, id, log_sense);
        let hover_pos = ui.input(|i| i.pointer.hover_pos());
        let first = tops.partition_point(|&t| t <= viewport.min.y).saturating_sub(1).min(display.len());
        let last = tops.partition_point(|&t| t < viewport.max.y).min(display.len());
        let mut rows: Vec<DrawnRow> = Vec::new();
        for k in first..last {
            let top = content.min.y + tops[k];
            let row_h = tops[k + 1] - tops[k];
            match &display[k] {
                DisplayRow::Line { log_idx, indent } => {
                    let i = *log_idx;
                    let l = &log[i];
                    let s = parse(l);
                    let mut job = line_job(st, l, &s);
                    if let Some(w) = if *indent { child_wrap_width } else { wrap_width } {
                        job.wrap.max_width = w;
                    }
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    if *indent {
                        let guide_x = content.min.x + text_indent + caret_size * 0.5;
                        ui.painter().line_segment(
                            [egui::pos2(guide_x, top), egui::pos2(guide_x, top + row_h)],
                            egui::Stroke::new(1.0, theme::divider()),
                        );
                    } else {
                        // One monospace space wide, then one more space.
                        let bar = egui::Rect::from_min_size(egui::pos2(content.min.x, top), Vec2::new(space, row_height));
                        let bar_color = match s.context {
                            Context::Server => Some(SERVER_BAR),
                            Context::Client => Some(CLIENT_BAR),
                            Context::None => None,
                        };
                        if let Some(c) = bar_color {
                            ui.painter().rect_filled(bar, 0.0, c);
                        }
                    }
                    let slot = ui.painter().add(egui::Shape::Noop);
                    // (as the earlier row layout spaced them: bar, gap, space, gap)
                    let pos = egui::pos2(
                        content.min.x + text_indent + if *indent { child_text_offset } else { 0.0 },
                        top,
                    );
                    ui.painter().galley(pos, galley.clone(), PRINT);
                    if !st.wrap_text {
                        widest = widest.max(pos.x - content.min.x + galley.size().x + space);
                    }
                    rows.push(DrawnRow {
                        top,
                        height: row_h,
                        kind: DrawnKind::Line { log_idx: i, pos, galley, slot },
                    });
                    drawn += 1;
                }
                DisplayRow::DownloadGroup {
                    key,
                    shown_start,
                    shown_end,
                    downloaded,
                    downloading,
                    expanded,
                    auto_expanded_by_filter,
                } => {
                    let first_log_idx = shown[*shown_start];
                    let last_log_idx = shown[*shown_end - 1];
                    let row_rect = egui::Rect::from_min_size(
                        egui::pos2(content.min.x, top),
                        Vec2::new(content_w, row_h),
                    );
                    let row_hovered = resp.hovered() && hover_pos.is_some_and(|p| row_rect.contains(p));
                    if row_hovered {
                        ui.painter().rect_filled(row_rect, egui::CornerRadius::same(2), theme::hover_bg());
                    }
                    let slot = ui.painter().add(egui::Shape::Noop);
                    let caret_cx = content.min.x + text_indent + caret_size * 0.5;
                    let tri_rect = egui::Rect::from_center_size(
                        egui::pos2(caret_cx, top + row_height * 0.5),
                        Vec2::splat(caret_size),
                    );
                    let glyph = if *expanded { "caret-down-filled" } else { "caret-right-filled" };
                    let caret_color = if row_hovered { kind_color(Kind::Info) } else { theme::text_dim() };
                    rustudio_engine::ti::paint(ui.painter(), tri_rect, glyph, caret_color);
                    let mut job = group_header_job(st, &log[first_log_idx], &log[last_log_idx], *downloaded, *downloading);
                    if let Some(w) = header_wrap_width {
                        job.wrap.max_width = w;
                    }
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    let pos = egui::pos2(content.min.x + text_indent + header_text_offset, top);
                    ui.painter().galley(pos, galley.clone(), PRINT);
                    if !st.wrap_text {
                        widest = widest.max(pos.x - content.min.x + galley.size().x + space);
                    }
                    let last_line_char_len = text_of(st, last_log_idx).chars().count();
                    rows.push(DrawnRow {
                        top,
                        height: row_h,
                        kind: DrawnKind::Group {
                            key: *key,
                            first_log_idx,
                            last_log_idx,
                            last_line_char_len,
                            expanded: *expanded,
                            auto_expanded_by_filter: *auto_expanded_by_filter,
                            pos,
                            galley,
                            slot,
                            rect: row_rect,
                        },
                    });
                    drawn += 1;
                }
            }
        }
        index.width = widest;

        let group_at = |p: egui::Pos2| -> Option<(u64, bool)> {
            rows.iter().find_map(|r| match &r.kind {
                DrawnKind::Group { key, auto_expanded_by_filter, rect, .. } if rect.contains(p) => {
                    Some((*key, *auto_expanded_by_filter))
                }
                _ => None,
            })
        };

        // Pointer → (line, char) on the lines drawn this frame;
        // above / below them clamps to the first / last.
        let at = |p: egui::Pos2, anchor_hint: Option<TextPos>| -> Option<TextPos> {
            let (first, last) = (rows.first()?, rows.last()?);
            let row_start = |r: &DrawnRow| match &r.kind {
                DrawnKind::Line { log_idx, .. } => (*log_idx, 0),
                DrawnKind::Group { first_log_idx, .. } => (*first_log_idx, 0),
            };
            let row_end = |r: &DrawnRow| match &r.kind {
                DrawnKind::Line { log_idx, galley, .. } => (*log_idx, galley.text().chars().count()),
                DrawnKind::Group { last_log_idx, last_line_char_len, .. } => (*last_log_idx, *last_line_char_len),
            };
            if p.y < first.top {
                return Some(row_start(first));
            }
            let row = rows.iter().rev().find(|r| p.y >= r.top).unwrap_or(last);
            if p.y >= row.top + row.height && std::ptr::eq(row, last) {
                return Some(row_end(last));
            }
            match &row.kind {
                DrawnKind::Line { log_idx, pos, galley, .. } => {
                    let c = galley.cursor_from_pos(p - *pos).index.0;
                    Some((*log_idx, c))
                }
                DrawnKind::Group {
                    first_log_idx,
                    last_log_idx,
                    last_line_char_len,
                    expanded,
                    ..
                } => {
                    if *expanded {
                        Some((*first_log_idx, 0))
                    } else if anchor_hint.is_some_and(|a| a.0 < *first_log_idx) {
                        Some((*last_log_idx, *last_line_char_len))
                    } else {
                        Some((*first_log_idx, 0))
                    }
                }
            }
        };
        let (pressed, down, ptr, now, shift, cmd) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.interact_pos(),
                i.time,
                i.modifiers.shift,
                i.modifiers.command || i.modifiers.ctrl,
            )
        });
        let text_on = |st: &OutputState, line: usize| {
            rows.iter()
                .find_map(|r| match &r.kind {
                    DrawnKind::Line { log_idx, galley, .. } if *log_idx == line => Some(galley.text().to_string()),
                    _ => None,
                })
                .unwrap_or_else(|| log.get(line).map(|_| text_of(st, line)).unwrap_or_default())
        };
        let anchor_hint = st.sel.drag.map(|(_, a, _)| a);
        let hit = ptr.and_then(|p| at(p, anchor_hint).map(|c| (p, c)));
        let in_view = resp.hovered() || (touch_mode && resp.contains_pointer());
        let tap_tol = if touch_mode { 16.0 } else { 6.0 };
        if resp.hovered() {
            if hover_pos.and_then(&group_at).is_some() {
                ui.set_cursor_icon(egui::CursorIcon::PointingHand);
            } else {
                ui.set_cursor_icon(egui::CursorIcon::Text);
                if cmd {
                    if let Some((_, c)) = hit {
                        if log.get(c.0).and_then(parse_script_location).is_some() {
                            ui.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    }
                }
            }
        }
        let clicked_group = if resp.clicked() {
            resp.interact_pointer_pos().or(ptr).and_then(&group_at)
        } else {
            None
        };
        if let Some((key, auto_expanded)) = clicked_group {
            st.toggle_group(key, auto_expanded);
            ui.ctx().request_repaint();
        }
        let pressed_on_group = pressed && in_view && ptr.and_then(&group_at).is_some();
        if pressed_on_group {
            ui.memory_mut(|m| m.request_focus(id));
            st.sel.drag = None;
        } else if let (true, Some((p, c))) = (pressed && in_view, hit) {
            if cmd {
                if let Some(loc) = log.get(c.0).and_then(parse_script_location) {
                    st.pending_open_script = Some(loc);
                }
            }
            ui.memory_mut(|m| m.request_focus(id));
            let count = match st.sel.press {
                Some((t, q, n)) if now - t < 0.45 && q.distance(p) < tap_tol => n % 3 + 1,
                _ => 1,
            };
            st.sel.press = Some((now, p, count));
            let text = text_on(st, c.0);
            let (a, b) = match count {
                1 if shift => (st.sel.anchor, c),
                1 => (c, c),
                2 => word_at(&text, c),
                _ => line_at(&text, c),
            };
            st.sel.anchor = a;
            st.sel.head = b;
            if drag_select {
                st.sel.drag = Some((count, a, b));
                if count == 1 && shift {
                    st.sel.drag = Some((1, a, a));
                }
            } else {
                st.sel.drag = None;
            }
        } else if let (true, Some((mode, a, b)), Some((p, c))) = (down, st.sel.drag, hit) {
            // Dragging: grow by chars, words or lines from the press.
            let (h0, h1) = match mode {
                1 => (c, c),
                2 => word_at(&text_on(st, c.0), c),
                _ => line_at(&text_on(st, c.0), c),
            };
            (st.sel.anchor, st.sel.head) = if mode == 1 {
                (a, c)
            } else if h0 < a {
                (b, h0)
            } else {
                (a, h1.max(b))
            };
            // Past the top / bottom edge: scroll along.
            let dy = if p.y < view.top() {
                view.top() - p.y
            } else if p.y > view.bottom() {
                view.bottom() - p.y
            } else {
                0.0
            };
            if dy != 0.0 {
                ui.scroll_with_delta(Vec2::new(0.0, dy.clamp(-row_height * 2.0, row_height * 2.0)));
                ui.ctx().request_repaint();
            }
        }
        if !down {
            st.sel.drag = None;
        }
        // Clicking anywhere else gives the keyboard back.
        if ui.input(|i| i.pointer.any_pressed()) && !resp.hovered() && ui.memory(|m| m.has_focus(id)) {
            ui.memory_mut(|m| m.surrender_focus(id));
        }

        // Paint the selection under each drawn line (and across collapsed groups).
        let (lo, hi) = if st.sel.anchor <= st.sel.head {
            (st.sel.anchor, st.sel.head)
        } else {
            (st.sel.head, st.sel.anchor)
        };
        if lo != hi {
            let fill = ui.visuals().selection.bg_fill;
            for drawn_row in &rows {
                match &drawn_row.kind {
                    DrawnKind::Line { log_idx: i, pos, galley, slot } => {
                        if *i < lo.0 || *i > hi.0 {
                            continue;
                        }
                        let n = galley.text().chars().count();
                        let a = if *i == lo.0 { lo.1.min(n) } else { 0 };
                        let b = if *i == hi.0 { hi.1.min(n) } else { n };
                        // One rect per visual row of the message; a selection running
                        // past an explicit line break covers its break too.
                        let mut shapes = Vec::new();
                        let mut start = 0;
                        let last_row = galley.rows.len().saturating_sub(1);
                        for (k, row) in galley.rows.iter().enumerate() {
                            let len = row.char_count_excluding_newline().0;
                            let (sa, sb) = (a.max(start), b.min(start + len));
                            let runs_on = if row.ends_with_newline {
                                b > start + len
                            } else {
                                k == last_row && *i < hi.0
                            };
                            if sa <= sb && (sa < sb || runs_on) {
                                let x0 = pos.x + row.pos.x + row.x_offset(egui::text::CharIndex(sa - start));
                                let x1 = pos.x + row.pos.x + row.x_offset(egui::text::CharIndex(sb - start))
                                    + if runs_on { space } else { 0.0 };
                                let r = egui::Rect::from_min_max(
                                    egui::pos2(x0, pos.y + row.min_y()),
                                    egui::pos2(x1, pos.y + row.max_y()),
                                );
                                shapes.push(egui::Shape::rect_filled(r, 0.0, fill));
                            }
                            start += row.char_count_including_newline().0;
                        }
                        ui.painter().set(*slot, egui::Shape::Vec(shapes));
                    }
                    DrawnKind::Group {
                        first_log_idx,
                        last_log_idx,
                        expanded,
                        pos,
                        galley,
                        slot,
                        ..
                    } => {
                        if !*expanded
                            && lo.0 <= *last_log_idx
                            && (hi.0 > *first_log_idx || (hi.0 == *first_log_idx && hi.1 > 0))
                        {
                            let r = egui::Rect::from_min_size(*pos, galley.size());
                            ui.painter().set(*slot, egui::Shape::rect_filled(r, 0.0, fill));
                        }
                    }
                }
            }
        }
    });

    let shown = &index.shown;
    // Keys while the Output has the keyboard: Ctrl+A, Ctrl+C, Esc.
    if ui.memory(|m| m.has_focus(id)) {
        let (all, copy, esc) = ui.input_mut(|i| {
            (
                i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A)),
                i.events.iter().any(|e| matches!(e, egui::Event::Copy | egui::Event::Cut)),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
            )
        });
        if let (true, Some(&f), Some(&l)) = (all, shown.first(), shown.last()) {
            st.sel.anchor = (f, 0);
            st.sel.head = (l, text_of(st, l).chars().count());
        }
        if esc {
            st.sel.head = st.sel.anchor;
        }
        if copy {
            let (lo, hi) = if st.sel.anchor <= st.sel.head { (st.sel.anchor, st.sel.head) } else { (st.sel.head, st.sel.anchor) };
            if lo != hi {
                let mut out = String::new();
                for &i in shown.iter().filter(|&&i| i >= lo.0 && i <= hi.0) {
                    let t = text_of(st, i);
                    let n = t.chars().count();
                    let a = if i == lo.0 { lo.1.min(n) } else { 0 };
                    let b = if i == hi.0 { hi.1.min(n) } else { n };
                    if !out.is_empty() || i > lo.0 {
                        out.push('\n');
                    }
                    out.extend(t.chars().skip(a).take(b.saturating_sub(a)));
                }
                let copied = out.trim_start_matches('\n').to_string();
                crate::android_bridge::clipboard_set(&copied);
                ui.ctx().copy_text(copied);
            }
        }
    }
    st.rows = index;
    drawn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_fits_when_resizing_a_side_dock() {
        let ctx = egui::Context::default();
        rustudio_engine::ti::install(&ctx);
        let mut state = OutputState::default();
        state.filter = "a long search query".repeat(10);
        for touch in [false, true] {
            for w in [50., 64., 104., 150., 182., 214., 240., 246., 300., 376., 440., 800.] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(w, 220.0))),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| {
                    state.toolbar(ui, touch);
                    assert!(ui.min_rect().width() <= w + 1.0, "touch={touch} w={w} {:?}", ui.min_rect());
                    assert!(ui.min_rect().height() <= 32.0);
                });
                output.textures_delta.clear();
            }
        }
    }

    fn line(level: Level, text: &str) -> LogLine {
        LogLine { at: "20:50:23.591".into(), level, text: text.into() }
    }

    /// Lines take Studio's kinds, contexts and "Script:line" sources.
    #[test]
    fn studio_line_format() {
        let p = line(Level::Info, "[Server] hello from a script  —  ServerScriptService.RefScript:1");
        let s = parse(&p);
        assert!(s.kind == Kind::Print && s.context == Context::Server);
        assert_eq!(s.message, "hello from a script");
        assert_eq!(s.source.as_deref(), Some("RefScript:1"));
        let wl = line(Level::Warn, "[Client] careful  —  Players.Player.PlayerScripts.RefLocal:2");
        let w = parse(&wl);
        assert!(w.kind == Kind::Warn && w.context == Context::Client);
        let il = line(Level::Info, "Opened place.rbxl (39 instances)");
        let i = parse(&il);
        assert!(i.kind == Kind::Info && i.source.is_none());
        let el = line(Level::Error, "[Server] ServerScriptService.RefScript:3: boom");
        let e = parse(&el);
        assert!(e.kind == Kind::Error);
        assert_eq!(e.source.as_deref(), Some("RefScript:3"));
        let sl = line(Level::Info, &format!("[Server] {STACK_MARK}Script 'ServerScriptService.RefScript', Line 3  —  ServerScriptService.RefScript:3"));
        let k = parse(&sl);
        assert!(k.kind == Kind::Info && k.context == Context::None);
        assert_eq!(k.message, "Script 'ServerScriptService.RefScript', Line 3");
        let mut st = OutputState::default();
        let text: String = line_job(&st, &p, &s).text;
        assert_eq!(text, "hello from a script - RefScript:1");
        st.show_timestamp = true;
        assert_eq!(line_job(&st, &p, &s).text, "20:50:23.591  hello from a script - RefScript:1");

        // Studio System messages (save / publish): SensitiveText purple, bold, filtered under All / System.
        let sysl = line(Level::System, "Published new changes in \"Baseplate\" to Roblox.");
        let sys = parse(&sysl);
        assert!(sys.kind == Kind::System && sys.context == Context::None && sys.source.is_none());
        assert_eq!(kind_color(sys.kind), SYSTEM);
        st.show_timestamp = false;
        let sys_job = line_job(&st, &sysl, &sys);
        assert_eq!(sys_job.text, "Published new changes in \"Baseplate\" to Roblox.");
        assert_eq!(sys_job.sections.len(), 1);
        assert_eq!(sys_job.sections[0].format.color, SYSTEM);
        assert_eq!(sys_job.sections[0].format.font_id.family, egui::FontFamily::Name("mono-bold".into()));
        assert!(wanted(&st, "", &sys, &sysl));
        st.messages = MessageFilter::System;
        assert!(wanted(&st, "", &sys, &sysl));
        assert!(!wanted(&st, "", &i, &il));
        st.messages = MessageFilter::Info;
        assert!(!wanted(&st, "", &sys, &sysl));
    }

    /// Drives `log_view` headless with mouse / key events.
    struct View {
        ctx: egui::Context,
        t: f64,
        width: f32,
        st: OutputState,
        log: Vec<LogLine>,
        copied: Option<String>,
    }

    impl View {
        fn new() -> Self {
            let log = vec![
                line(Level::Info, "[Server] hello world  —  ServerScriptService.A:1"),
                line(Level::Info, "[Client] second line here  —  Players.B:2"),
                line(Level::Warn, "[Server] third warning  —  ServerScriptService.C:3"),
            ];
            let ctx = egui::Context::default();
            rustudio_engine::ti::install(&ctx);
            let mut v = View { ctx, t: 0.0, width: 800.0, st: OutputState::default(), log, copied: None };
            v.frame(vec![]);
            v.frame(vec![]);
            v
        }
        fn frame(&mut self, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                time: Some(self.t),
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(self.width, 300.0))),
                ..Default::default()
            };
            let (st, log) = (&mut self.st, &self.log);
            let mut fo = self.ctx.run_ui(input, |ui| {
                log_view(ui, st, log);
            });
            fo.textures_delta.clear();
            for c in fo.platform_output.commands {
                if let egui::OutputCommand::CopyText(s) = c {
                    self.copied = Some(s);
                }
            }
            self.t += 1.0 / 60.0;
        }
        /// Screen point of char `c` on shown line `row` (monospace).
        fn at(&self, row: usize, c: usize) -> egui::Pos2 {
            let w = self.ctx.fonts_mut(|f| f.glyph_width(&mono_font(), 'x'));
            // Narrow docks leave a four-point gap after the context bar.
            let gap = self.ctx.global_style().spacing.item_spacing.x;
            let left = if self.width < 320.0 { w + 4.0 } else { 2.0 * w + 2.0 * gap };
            egui::pos2(left + w * (c as f32 + 0.3), line_h() * (row as f32 + 0.5))
        }
        fn btn(&mut self, p: egui::Pos2, down: bool) {
            self.frame(vec![egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: down,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            for i in 1..=8 {
                self.frame(vec![egui::Event::PointerMoved(from + (to - from) * (i as f32 / 8.0))]);
            }
        }
        fn copy(&mut self) -> String {
            self.copied = None;
            self.frame(vec![egui::Event::Copy]);
            self.copied.clone().unwrap_or_default()
        }
    }

    #[test]
    fn select_across_lines_and_copy() {
        let mut v = View::new();
        let (p, q) = (v.at(0, 6), v.at(1, 6));
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "world - A:1\nsecond");
    }

    #[test]
    fn double_click_word_and_drag_words() {
        let mut v = View::new();
        let p = v.at(0, 7);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.btn(p, false);
        v.btn(p, true);
        v.frame(vec![]);
        v.frame(vec![]);
        assert_eq!(v.copy(), "world");
        let q = v.at(1, 2);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "world - A:1\nsecond");
    }

    #[test]
    fn triple_click_line_and_drag_lines() {
        let mut v = View::new();
        let p = v.at(1, 3);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        for _ in 0..2 {
            v.btn(p, true);
            v.btn(p, false);
        }
        v.btn(p, true);
        assert_eq!(v.copy(), "second line here - B:2");
        let q = v.at(2, 1);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "second line here - B:2\nthird warning - C:3");
    }

    #[test]
    fn ctrl_a_selects_everything() {
        let mut v = View::new();
        let p = v.at(0, 1);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.btn(p, false);
        v.frame(vec![egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::COMMAND,
        }]);
        assert_eq!(v.copy(), "hello world - A:1\nsecond line here - B:2\nthird warning - C:3");
    }

    #[test]
    fn filtered_output_indexes_appends_and_rebuilds_after_drain() {
        let mut v = View::new();
        v.st.contexts = ContextFilter::Server;
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2]);

        v.log.push(line(Level::Warn, "[Client] hidden warning"));
        v.log.push(line(Level::Info, "[Server] extra line\ncontinued"));
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2, 4]);
        assert_eq!(v.st.rows.height, 4.0 * v.st.rows.row_height);

        v.log.drain(..2);
        v.st.log_drained(2);
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 2]);
        assert_eq!(v.st.rows.height, 3.0 * v.st.rows.row_height);
    }

    #[test]
    fn multi_line_messages_take_their_height() {
        let mut v = View::new();
        v.log.insert(1, line(Level::Info, "[Server] banner top\nbanner mid\nbanner end  —  ServerScriptService.D:4"));
        v.st.log_cleared();
        v.frame(vec![]);
        // Visual rows: 0 hello, 1-3 banner, 4 second line.
        let p = v.at(4, 1);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        for _ in 0..3 {
            v.btn(p, true);
            v.btn(p, false);
        }
        assert_eq!(v.copy(), "second line here - B:2");
        // Triple-click the banner's middle line, drag to its last.
        let (p, q) = (v.at(2, 2), v.at(3, 2));
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.frame(vec![]);
        v.t += 1.0;
        for _ in 0..2 {
            v.btn(p, true);
            v.btn(p, false);
        }
        v.btn(p, true);
        assert_eq!(v.copy(), "banner mid\n");
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "banner mid\nbanner end - D:4");
        // Char drag from the banner's top into the next message.
        let (p, q) = (v.at(1, 7), v.at(4, 6));
        v.t += 1.0;
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(v.copy(), "top\nbanner mid\nbanner end - D:4\nsecond");
    }

    #[test]
    fn wrapping_defaults_on_and_updates_layout_and_selection() {
        let mut v = View::new();
        assert!(v.st.wrap_text);
        v.log = vec![
            line(Level::Info, "alpha beta gamma delta epsilon zeta eta theta iota kappa"),
            line(Level::Info, "after wrap"),
        ];
        v.st.log_cleared();
        v.width = 220.0;
        v.frame(vec![]);
        v.frame(vec![]);

        let row_h = v.st.rows.row_height;
        let first_h = v.st.rows.tops[1] - v.st.rows.tops[0];
        let wrapped_rows = (first_h / row_h).round() as usize;
        assert!(wrapped_rows >= 2, "expected long line to wrap at 220px, got height {first_h} (row_h {row_h})");
        assert_eq!(v.st.rows.width, 0.0, "wrapping should not grow horizontal content width");

        // Drag from row 0 across the wrapped visual rows into the second log line.
        let p = v.at(0, 6);
        let q = v.at(wrapped_rows, 5);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(
            v.copy(),
            "beta gamma delta epsilon zeta eta theta iota kappa\nafter",
        );

        // Enabling timestamps while wrapped rebuilds heights to fit the longer prefix.
        v.st.show_timestamp = true;
        v.frame(vec![]);
        assert!(v.st.rows.tops[1] >= first_h);

        // Widening the panel reduces the wrapped height back to a single row per line.
        v.width = 900.0;
        v.frame(vec![]);
        assert_eq!(v.st.rows.tops[1] - v.st.rows.tops[0], row_h);

        // Turning wrapping off keeps long lines on a single row and tracks horizontal width.
        v.width = 220.0;
        v.st.wrap_text = false;
        v.frame(vec![]);
        assert_eq!(v.st.rows.tops[1] - v.st.rows.tops[0], row_h);
        assert!(v.st.rows.width > 220.0);
    }

    #[test]
    fn extracts_clickable_script_locations() {
        let a = line(Level::Info, "[Server] hello  —  ServerScriptService.RefScript:12");
        assert_eq!(
            parse_script_location(&a),
            Some(("ServerScriptService.RefScript".into(), Some(12)))
        );
        let b = line(Level::Error, "[Server] ServerScriptService.RefScript:3: boom");
        assert_eq!(
            parse_script_location(&b),
            Some(("ServerScriptService.RefScript".into(), Some(3)))
        );
        let c = line(Level::Info, "Opened place.rbxl (39 instances)");
        assert_eq!(parse_script_location(&c), None);
    }

    fn line_at_ts(at: &str, level: Level, text: &str) -> LogLine {
        LogLine { at: at.into(), level, text: text.into() }
    }

    fn click_row(v: &mut View, display_row: usize) {
        let p = egui::pos2(40.0, line_h() * (display_row as f32 + 0.5));
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.btn(p, false);
        v.frame(vec![]);
    }

    #[test]
    fn single_downloaded_asset_stays_ungrouped() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "Opened place.rbxl (39 instances)"),
            line(Level::Info, "Downloaded asset 12224170"),
            line(Level::Info, "[Server] ready  —  ServerScriptService.Main:1"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);

        assert_eq!(v.st.rows.shown, [0, 1, 2]);
        assert_eq!(
            v.st.rows.display,
            vec![
                DisplayRow::Line { log_idx: 0, indent: false },
                DisplayRow::Line { log_idx: 1, indent: false },
                DisplayRow::Line { log_idx: 2, indent: false },
            ]
        );
        assert_eq!(v.st.rows.height, 3.0 * v.st.rows.row_height);
    }

    #[test]
    fn consecutive_downloads_collapse_and_expand_on_click() {
        let mut v = View::new();
        v.log = vec![
            line_at_ts("20:50:23.100", Level::Info, "Opened place.rbxl (39 instances)"),
            line_at_ts("20:50:23.200", Level::Info, "Downloaded asset 12224170"),
            line_at_ts("20:50:23.350", Level::Info, "Downloaded asset 9624577540"),
            line_at_ts("20:50:23.500", Level::Info, "Downloaded asset 5849956542"),
            line_at_ts("20:50:23.600", Level::Info, "[Server] ready  —  ServerScriptService.Main:1"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);

        // Collapsed by default: normal line + 1 header row + normal line = 3 display rows.
        assert_eq!(v.st.rows.display.len(), 3);
        assert_eq!(
            v.st.rows.display[1],
            DisplayRow::DownloadGroup {
                key: 1,
                shown_start: 1,
                shown_end: 4,
                downloaded: 3,
                downloading: 0,
                expanded: false,
                auto_expanded_by_filter: false,
            }
        );
        assert_eq!(v.st.rows.height, 3.0 * v.st.rows.row_height);

        // Verify header summary and timestamp formatting.
        let hdr_plain = group_header_job(&v.st, &v.log[1], &v.log[3], 3, 0);
        assert_eq!(hdr_plain.text, "Downloaded 3 assets");
        assert_eq!(hdr_plain.sections[0].format.color, kind_color(Kind::Info));
        v.st.show_timestamp = true;
        let hdr_ts = group_header_job(&v.st, &v.log[1], &v.log[3], 3, 0);
        assert_eq!(hdr_ts.text, "20:50:23.200 - 20:50:23.500  Downloaded 3 assets");
        let hdr_same_ts = group_header_job(&v.st, &v.log[1], &v.log[1], 3, 0);
        assert_eq!(hdr_same_ts.text, "20:50:23.200  Downloaded 3 assets");
        v.st.show_timestamp = false;
        v.frame(vec![]);

        // Click the header row (row 1) -> expands to header + 3 indented child rows (6 total).
        click_row(&mut v, 1);
        assert_eq!(v.st.rows.display.len(), 6);
        assert_eq!(
            v.st.rows.display,
            vec![
                DisplayRow::Line { log_idx: 0, indent: false },
                DisplayRow::DownloadGroup {
                    key: 1,
                    shown_start: 1,
                    shown_end: 4,
                    downloaded: 3,
                    downloading: 0,
                    expanded: true,
                    auto_expanded_by_filter: false,
                },
                DisplayRow::Line { log_idx: 1, indent: true },
                DisplayRow::Line { log_idx: 2, indent: true },
                DisplayRow::Line { log_idx: 3, indent: true },
                DisplayRow::Line { log_idx: 4, indent: false },
            ]
        );
        assert_eq!(v.st.rows.height, 6.0 * v.st.rows.row_height);

        // Triple-click the second child (display row 3 -> log_idx 2) and copy its text.
        let child_p = egui::pos2(120.0, line_h() * 3.5);
        v.t += 1.0;
        v.frame(vec![egui::Event::PointerMoved(child_p)]);
        for _ in 0..3 {
            v.btn(child_p, true);
            v.btn(child_p, false);
        }
        assert_eq!(v.copy(), "Downloaded asset 9624577540");

        // Click the header row again -> collapses back to 3 rows.
        click_row(&mut v, 1);
        assert_eq!(v.st.rows.display.len(), 3);
        assert_eq!(v.st.rows.height, 3.0 * v.st.rows.row_height);
    }

    #[test]
    fn non_download_line_splits_into_two_independent_groups() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "Downloaded asset 101"),
            line(Level::Info, "Downloaded asset 102"),
            line(Level::Warn, "[Server] heads up  —  ServerScriptService.A:1"),
            line(Level::Info, "Downloaded asset 201"),
            line(Level::Info, "Downloaded asset 202"),
            line(Level::Info, "Downloaded asset 203"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);

        // Group 1 (2 items), Warn line, Group 2 (3 items) = 3 display rows.
        assert_eq!(v.st.rows.display.len(), 3);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { key: 0, downloaded: 2, expanded: false, .. }
        ));
        assert_eq!(v.st.rows.display[1], DisplayRow::Line { log_idx: 2, indent: false });
        assert!(matches!(
            v.st.rows.display[2],
            DisplayRow::DownloadGroup { key: 3, downloaded: 3, expanded: false, .. }
        ));

        // Expanding only the second group keeps the first group collapsed.
        click_row(&mut v, 2);
        assert_eq!(v.st.rows.display.len(), 6);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { key: 0, expanded: false, .. }
        ));
        assert!(matches!(
            v.st.rows.display[2],
            DisplayRow::DownloadGroup { key: 3, expanded: true, .. }
        ));
        assert_eq!(v.st.rows.display[3], DisplayRow::Line { log_idx: 3, indent: true });
        assert_eq!(v.st.rows.display[4], DisplayRow::Line { log_idx: 4, indent: true });
        assert_eq!(v.st.rows.display[5], DisplayRow::Line { log_idx: 5, indent: true });

        // Filtering to Info removes the Warn line between them so all 5 become one consecutive group.
        v.st.messages = MessageFilter::Info;
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [0, 1, 3, 4, 5]);
        assert_eq!(v.st.rows.display.len(), 1);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { key: 0, downloaded: 5, expanded: false, .. }
        ));
    }

    #[test]
    fn search_filter_finds_asset_id_inside_collapsed_group() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "Downloaded asset 12224170"),
            line(Level::Info, "Downloaded asset 9624577540"),
            line(Level::Info, "Downloaded asset 9624579999"),
            line(Level::Info, "Downloaded asset 5849956542"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);

        // Starts collapsed into 1 header row.
        assert_eq!(v.st.rows.display.len(), 1);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { downloaded: 4, expanded: false, .. }
        ));

        // Exact asset ID filter matches 1 line -> shown directly ungrouped.
        v.st.filter = "9624577540".into();
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [1]);
        assert_eq!(v.st.rows.display, vec![DisplayRow::Line { log_idx: 1, indent: false }]);

        // Partial ID filter matching 2 consecutive assets auto-expands so IDs are visible.
        v.st.filter = "962457".into();
        v.frame(vec![]);
        assert_eq!(v.st.rows.shown, [1, 2]);
        assert_eq!(v.st.rows.display.len(), 3);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { downloaded: 2, expanded: true, auto_expanded_by_filter: true, .. }
        ));
        assert_eq!(v.st.rows.display[1], DisplayRow::Line { log_idx: 1, indent: true });
        assert_eq!(v.st.rows.display[2], DisplayRow::Line { log_idx: 2, indent: true });

        // Clearing the filter restores the default collapsed group.
        v.st.filter.clear();
        v.frame(vec![]);
        assert_eq!(v.st.rows.display.len(), 1);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { downloaded: 4, expanded: false, .. }
        ));
    }

    #[test]
    fn appending_and_draining_preserves_group_expansion_state() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "Opened place.rbxl"),
            line(Level::Info, "Downloaded asset 1"),
            line(Level::Info, "Downloaded asset 2"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);
        assert_eq!(v.st.rows.display.len(), 2);

        // Expand the trailing group (key = 1).
        click_row(&mut v, 1);
        assert_eq!(v.st.rows.display.len(), 4);

        // Stream 2 more downloads into the same trailing run -> stays expanded with same key.
        v.log.push(line(Level::Info, "Downloaded asset 3"));
        v.log.push(line(Level::Info, "Downloaded asset 4"));
        v.frame(vec![]);
        assert_eq!(v.st.rows.display.len(), 6);
        assert!(matches!(
            v.st.rows.display[1],
            DisplayRow::DownloadGroup { key: 1, downloaded: 4, expanded: true, .. }
        ));
        assert_eq!(v.st.rows.display[5], DisplayRow::Line { log_idx: 4, indent: true });

        // Drain the leading non-download line -> monotonic key stays 1, group stays expanded.
        v.log.drain(..1);
        v.st.log_drained(1);
        v.frame(vec![]);
        assert_eq!(v.st.rows.display.len(), 5);
        assert!(matches!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup { key: 1, downloaded: 4, expanded: true, .. }
        ));
    }

    #[test]
    fn downloading_lines_group_but_failures_and_script_prints_do_not() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "Downloading asset 11"),
            line(Level::Info, "Downloading asset 12"),
            line(Level::Info, "Downloading asset failed for asset id 0.  Is the asset id correct and is the asset type \"Model\"?"),
            line(Level::Info, "Asset 13 could not be downloaded: 404"),
            line(Level::Info, "[Server] Downloaded asset 14  —  ServerScriptService.A:1"),
            line(Level::Info, "[Server] Downloaded asset 15  —  ServerScriptService.A:2"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);

        // First two "Downloading asset" info lines collapse; the failure and script prints stay separate.
        assert_eq!(v.st.rows.display.len(), 5);
        assert_eq!(
            v.st.rows.display[0],
            DisplayRow::DownloadGroup {
                key: 0,
                shown_start: 0,
                shown_end: 2,
                downloaded: 0,
                downloading: 2,
                expanded: false,
                auto_expanded_by_filter: false,
            }
        );
        assert_eq!(group_summary(0, 2), "Downloading 2 assets");
        assert_eq!(v.st.rows.display[1], DisplayRow::Line { log_idx: 2, indent: false });
        assert_eq!(v.st.rows.display[2], DisplayRow::Line { log_idx: 3, indent: false });
        assert_eq!(v.st.rows.display[3], DisplayRow::Line { log_idx: 4, indent: false });
        assert_eq!(v.st.rows.display[4], DisplayRow::Line { log_idx: 5, indent: false });
    }

    #[test]
    fn selecting_across_collapsed_group_copies_cleanly() {
        let mut v = View::new();
        v.log = vec![
            line(Level::Info, "[Server] before  —  ServerScriptService.A:1"),
            line(Level::Info, "Downloaded asset 10"),
            line(Level::Info, "Downloaded asset 20"),
            line(Level::Info, "[Server] after  —  ServerScriptService.B:2"),
        ];
        v.st.log_cleared();
        v.frame(vec![]);
        v.frame(vec![]);
        assert_eq!(v.st.rows.display.len(), 3);

        // Drag from row 0 ("before - A:1") across collapsed group (row 1) to row 2 ("after - B:2").
        let p = v.at(0, 0);
        let q = v.at(2, 5);
        v.frame(vec![egui::Event::PointerMoved(p)]);
        v.btn(p, true);
        v.drag(p, q);
        v.btn(q, false);
        assert_eq!(
            v.copy(),
            "before - A:1\nDownloaded asset 10\nDownloaded asset 20\nafter",
        );
    }

    #[test]
    fn parses_multi_client_player_tags_as_client_context() {
        let l = line(Level::Info, "[Player2] hi from p2  —  Players.Player2.PlayerScripts.Main:7");
        let p = parse(&l);
        assert!(p.context == Context::Client);
        assert_eq!(p.message, "[Player2] hi from p2");
        assert_eq!(p.source.as_deref(), Some("Main:7"));
        assert_eq!(
            parse_script_location(&l),
            Some(("Players.Player2.PlayerScripts.Main".to_string(), Some(7)))
        );
    }

    #[test]
    fn rose_vampire_output_info_uses_dedicated_info_color_distinct_from_error() {
        let _guard = crate::addons::THEME_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = theme::palette();

        let reg = rustudio_addons::AddonRegistry::discover(
            &rustudio_addons::DiscoveryConfig::builtins_only(),
        );
        let rv = reg
            .find_ui_theme(rustudio_addons::ROSE_VAMPIRE_ADDON_ID)
            .expect("built-in Rose Vampire UI theme must exist");
        theme::set_palette(&crate::addons::to_engine_palette(&rv.theme));

        let info = kind_color(Kind::Info);
        let err = kind_color(Kind::Error);
        assert_eq!(info, Color32::from_rgb(0x8f, 0xa8, 0xd6));
        assert_eq!(err, Color32::from_rgb(0xff, 0x4d, 0x6a));
        assert_ne!(info, theme::select());
        // Info should read cool/blue rather than red so errors stand out immediately.
        assert!(info.b() > info.r());

        theme::set_palette(&prev);
    }
}
