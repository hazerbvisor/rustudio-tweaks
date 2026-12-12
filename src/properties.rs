//! The Properties panel, drawn like Studio's (checks/ui/studio/props-*.png):
//! a filter field, then category bands (25 px, (32, 34, 39), bold name and
//! a ▼ / ▶ to fold) over two-column rows (21 px with a 1-px (32, 34, 39)
//! separator; names indented 25 px; the divider at 48 % of the width).
//! Text (188, 190, 200), read-only rows (73, 77, 90). Values as Studio shows
//! them: check boxes, colour swatches with "[r, g, b]" (and the BrickColor
//! name when the colour is one), enum and BrickColor drop-downs, vectors as
//! "x, y, z" that unfold into X / Y / Z, CFrames as Position / Orientation.
//! Which rows, in which category and order: src/props_layout.rs.

use std::collections::{HashMap, HashSet};

use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use glam::{Mat3, Vec3};
use rbx_dom_weak::types::{
    BrickColor, Color3, Color3uint8, ColorSequence, ColorSequenceKeypoint, CustomPhysicalProperties, Enum,
    Font as RbxFont, FontStyle, FontWeight, NumberRange, NumberSequence, NumberSequenceKeypoint, PhysicalProperties,
    Rect as RbxRect, Ref, Tags, UDim, UDim2, Variant, Vector2, Vector2int16, Vector3, Vector3int16,
};
use rbx_dom_weak::ustr;

use crate::app::Editor;
use rustudio_core::doc;
use rustudio_core::math::Xform;
use crate::props_layout::{Category, Frame, Row};

pub(crate) const ROW_H: f32 = 21.0;
pub(crate) const CAT_H: f32 = 25.0;
pub(crate) const INDENT: f32 = 25.0;
pub(crate) const DIVIDER: f32 = 0.50;
/// Minimum name column width when space allows so common property names like
/// `MaterialVariant` fit cleanly without clipping.
const MIN_NAME_COL: f32 = 136.0;
/// Minimum value column width preserved so narrow panels never starve values.
const MIN_VALUE_COL: f32 = 104.0;
/// Upper bound on the name column's share of total width.
const MAX_NAME_FRAC: f32 = 0.58;
/// Breathing room between a property label and the vertical column divider.
const LABEL_RIGHT_PAD: f32 = 6.0;

#[inline]
fn is_dark_theme() -> bool {
    rustudio_engine::theme::appearance() == rustudio_engine::theme::Appearance::Dark
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let lin = |ch: u8| {
            let s = ch as f32 / 255.0;
            if s <= 0.039_28 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Ensures foreground text painted on `bg` (e.g. `row_sel()`) maintains strong
/// WCAG contrast across both dark and light themes.
fn contrast_fg_on(bg: Color32, base: Color32, text_col: Color32, sel_text: Color32) -> Color32 {
    if contrast_ratio(base, bg) >= 4.5 {
        return base;
    }
    if contrast_ratio(sel_text, bg) >= contrast_ratio(text_col, bg) {
        sel_text
    } else {
        text_col
    }
}

#[inline]
fn row_sel_fg(base: Color32) -> Color32 {
    contrast_fg_on(
        row_sel(),
        base,
        text(),
        rustudio_engine::theme::selection_text(),
    )
}

/// Computes the x-coordinate of the vertical divider between the property name
/// and value columns inside row rect `r`.
pub(crate) fn divider_x(r: Rect) -> f32 {
    let w = r.width().max(0.0);
    let ideal = (w * DIVIDER).round();
    let max_name = (w - MIN_VALUE_COL).clamp(ideal, (w * MAX_NAME_FRAC).round());
    let name_w = ideal.max(MIN_NAME_COL.min(max_name));
    r.min.x + name_w.clamp(0.0, w)
}

/// 1-px row/column separator line: crisp `divider()` in light theme, Studio's
/// `band()` colour in dark theme.
#[inline]
fn grid_line() -> Color32 {
    if is_dark_theme() {
        band()
    } else {
        rustudio_engine::theme::divider()
    }
}

/// Layouts a single-line property label with clean ellipsis (`…`) truncation
/// inside `max_width` so text never hard-clips mid-character.
fn layout_elided_label(
    ui: &egui::Ui,
    name: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        name.to_string(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Property row primary text colour, derived dynamically from the active UI theme.
#[inline]
pub fn text() -> Color32 {
    let t = rustudio_engine::theme::text();
    if is_dark_theme() && t == rustudio_engine::theme::defaults::TEXT {
        Color32::from_rgb(188, 190, 200)
    } else {
        t
    }
}

/// Property row read-only text colour, derived dynamically from the active UI theme.
#[inline]
pub fn read_only() -> Color32 {
    let d = rustudio_engine::theme::text_dim();
    if is_dark_theme() && d == rustudio_engine::theme::defaults::TEXT_DIM {
        Color32::from_rgb(73, 77, 90)
    } else {
        d
    }
}

/// Category header band and row grid separator colour.
#[inline]
pub fn band() -> Color32 {
    rustudio_engine::theme::panel_dark()
}

/// Unchecked checkbox / placeholder swatch background.
#[inline]
fn box_off() -> Color32 {
    rustudio_engine::theme::panel_alt()
}

#[inline]
fn row_sel() -> Color32 {
    if is_dark_theme() && rustudio_engine::theme::select_bg() == rustudio_engine::theme::defaults::SELECT_BG {
        Color32::from_rgb(19, 35, 93)
    } else {
        rustudio_engine::theme::select_bg()
    }
}

#[inline]
fn dropdown_bg(hovered: bool) -> Color32 {
    if hovered {
        rustudio_engine::theme::active_tab()
    } else {
        rustudio_engine::theme::panel_alt()
    }
}
pub(crate) const FONT: f32 = 12.5;

#[derive(Default)]
pub struct PropertiesState {
    pub filter: String,
    /// Folded categories (Surface starts folded, as in Studio).
    folded: HashSet<String>,
    unfolded: HashSet<String>,
    /// Unfolded vector rows ("Size", "CFrame.Position"…).
    open_rows: HashSet<String>,
    /// The cell being typed into: (row key, text).
    editing: Option<(String, String)>,
    /// Initial formatted text when `editing` opened; commits are skipped if
    /// the user never changed the text (prevents 3-decimal `fmt_num` blur truncation).
    edit_initial: Option<String>,
    /// True from the click that opens a text cell until `TextEdit` has focus
    /// and its full-selection range has been applied.
    select_all_pending: bool,
    /// Frame number on which `editing` was opened (avoids closing on the opening click).
    edit_open_frame: u64,
    /// Last observed soft-keyboard height (dp) in `properties_ui`, used to
    /// scroll the active edited row back into view when the mobile keyboard opens.
    last_ime_h: f32,
    /// True on the frame the soft keyboard grew/opened in `properties_ui`.
    ime_grew_this_frame: bool,
    /// The word a double-click selected, held until the button is released
    /// (egui would otherwise select on release and flash a caret on press).
    /// Quick presses counted toward double/triple click: frame, count, time, place.
    press_frame: u64,
    press_count: u8,
    press_time: f64,
    press_pos: Option<Pos2>,
    /// A drag selecting text: (click count, anchor start, anchor end).
    drag: Option<(u8, usize, usize)>,
    /// The edit box as last laid out: (row key, galley, text origin, rect).
    edit_layout: Option<(String, std::sync::Arc<egui::Galley>, Pos2, Rect)>,
    cache: HashMap<(String, bool), Vec<Category>>,
    /// Row labels drawn last frame, in order (the self-test reads them).
    pub drawn: Vec<String>,
    /// Studio's BrickColor palette popup, when open.
    pub brick_popup: Option<crate::color_editors::BrickPopup>,
    /// The ribbon Color button's BrickColor popup (crate::ribbon_quick).
    pub ribbon_brick: Option<crate::color_editors::BrickPopup>,
    /// Studio's Select Color dialog, when open.
    pub color_dialog: Option<crate::color_editors::ColorDialog>,
    /// Floating Roblox Studio-style NumberSequence curve editor, when open.
    pub number_seq_editor: Option<crate::number_sequence_editor::NumberSequenceEditor>,
    /// Floating Roblox Studio-style ColorSequence gradient editor, when open.
    pub color_seq_editor: Option<crate::color_sequence_editor::ColorSequenceEditor>,
    /// The dialog's 16 custom colours (kept for the session, as Qt does).
    pub custom_colors: [Option<[u8; 3]>; 16],
    /// A slider being dragged: the property and the values before.
    pub slider_drag: Option<SliderDrag>,
    /// The ranged row last clicked: its editor stays shown (Studio shows it
    /// on the selected row; rustudio also on hover).
    pub active_row: Option<String>,
    active_for: Option<Ref>,
    /// Each drawn row's rect, by property name (the self-test reads them).
    pub row_rects: HashMap<String, Rect>,
    /// Active Instance (`Variant::Ref`) property picker: clicking an instance
    /// in Explorer or the 3D viewport assigns it to `prop` without changing selection.
    pub ref_pick: Option<RefPick>,
    /// Type-ahead buffer for an open Properties enum dropdown popup.
    enum_type_buf: String,
    /// `egui` input time (`f64` seconds) of the last character typed in an enum popup.
    enum_type_at: Option<f64>,
    /// Which enum popup currently owns `enum_type_buf`.
    enum_type_popup: Option<egui::Id>,
    /// True while any Properties enum dropdown popup is open (suppresses
    /// viewport WASD and editor shortcuts so typing selects enum entries).
    pub enum_popup_open: bool,
    /// Cached undirected rigid-joint adjacency map `(doc_id, journal_end, links)`
    /// used by Edit-mode Mass/Assembly readouts so multi-selecting parts never
    /// rescans the entire DataModel per part per property row.
    rigid_links: std::cell::RefCell<
        Option<(u64, u64, std::rc::Rc<rustc_hash::FxHashMap<Ref, Vec<Ref>>>)>,
    >,
}

#[derive(Clone, Debug)]
pub struct RefPick {
    pub prop: String,
    pub targets: Vec<Ref>,
    pub expected_class: String,
}

pub struct SliderDrag {
    pub prop: String,
    pub originals: Vec<(Ref, Variant)>,
}

/// A number property's value as f64.
fn number_of(v: &Variant) -> Option<f64> {
    match v {
        Variant::Float32(f) => Some(*f as f64),
        Variant::Float64(f) => Some(*f),
        Variant::Int32(i) => Some(*i as f64),
        Variant::Int64(i) => Some(*i as f64),
        _ => None,
    }
}

/// `x` in the same number type as `like`.
fn number_like(like: &Variant, x: f64) -> Variant {
    match like {
        Variant::Float64(_) => Variant::Float64(x),
        Variant::Int32(_) => Variant::Int32(x.round() as i32),
        Variant::Int64(_) => Variant::Int64(x.round() as i64),
        _ => Variant::Float32(x as f32),
    }
}

/// `rgb` in the same colour type as `like` (Color3uint8 for parts, constant
/// 2-stop ColorSequence for UIGradient.Color).
fn color_variant(like: &Variant, c: [u8; 3]) -> Variant {
    let c3 = Color3::new(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0);
    match like {
        Variant::Color3(_) => Variant::Color3(c3),
        Variant::ColorSequence(_) => Variant::ColorSequence(ColorSequence {
            keypoints: vec![ColorSequenceKeypoint::new(0.0, c3), ColorSequenceKeypoint::new(1.0, c3)],
        }),
        _ => Variant::Color3uint8(Color3uint8::new(c[0], c[1], c[2])),
    }
}

fn has_prop(class: &str, name: &str) -> bool {
    if class == "MaterialService" && name == "Use2022Materials" {
        return true;
    }
    let db = doc::db();
    if let Some(desc) = db.classes.get(class) {
        if db.superclasses_iter(desc).any(|c| c.properties.contains_key(name)) {
            return true;
        }
    }
    // Fall back to the Studio API dump for newer properties omitted from
    // rbx_reflection_database (e.g. Folder.IconTint, MaterialService.<Material>Name).
    if let Some(api) = rustudio_core::api::get() {
        let mut cur = Some(class);
        while let Some(c) = cur {
            let Some(k) = api.classes.get(c) else { break };
            if let Some(m) = k.members.get(name) {
                if m.kind == rustudio_core::api::Kind::Property {
                    return true;
                }
            }
            cur = k.superclass.as_deref();
        }
    }
    false
}

/// Timeout (seconds) before an enum dropdown's type-ahead search buffer resets,
/// matching Studio's ~1 second keyboard search window.
const ENUM_TYPEAHEAD_TIMEOUT_S: f64 = 1.0;

/// Feeds typed text into an enum dropdown's type-ahead buffer and returns the
/// index of the matched item in `items`, if any.
///
/// - Resets `buf` after [`ENUM_TYPEAHEAD_TIMEOUT_S`] of inactivity.
/// - Matches item names case-insensitively by prefix.
/// - Pressing the same single letter repeatedly (e.g. `"s"` -> `"s"`) cycles
///   through items starting with that letter after `current_idx` (wrapping).
fn enum_typeahead_step(
    items: &[(String, u32)],
    current_idx: Option<usize>,
    buf: &mut String,
    last_at: &mut Option<f64>,
    now: f64,
    typed: &str,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let timed_out = last_at.is_none_or(|t| (now - t) > ENUM_TYPEAHEAD_TIMEOUT_S);
    let mut added = String::new();
    for ch in typed.chars() {
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() && (timed_out || buf.is_empty()) && added.is_empty() {
            continue;
        }
        for lc in ch.to_lowercase() {
            added.push(lc);
        }
    }
    if added.is_empty() {
        return None;
    }
    if timed_out {
        buf.clear();
    }
    buf.push_str(&added);
    *last_at = Some(now);

    let starts_with_ci = |label: &str, prefix: &str| {
        let mut li = label.chars().flat_map(char::to_lowercase);
        for pc in prefix.chars() {
            if li.next() != Some(pc) {
                return false;
            }
        }
        true
    };
    let next_matching = |prefix: &str, after: Option<usize>| -> Option<usize> {
        let len = items.len();
        let start = after.map(|i| (i + 1) % len).unwrap_or(0);
        (0..len)
            .map(|o| (start + o) % len)
            .find(|&idx| starts_with_ci(&items[idx].0, prefix))
    };

    if buf.chars().count() == 1 {
        // Single-character search: if the current item already starts with this
        // letter, advance to the next matching item so repeated presses cycle.
        let cur_matches = current_idx
            .and_then(|i| items.get(i))
            .is_some_and(|(label, _)| starts_with_ci(label, buf));
        return if cur_matches {
            next_matching(buf, current_idx)
        } else {
            items.iter().position(|(label, _)| starts_with_ci(label, buf))
        };
    }

    if let Some(idx) = items.iter().position(|(label, _)| starts_with_ci(label, buf)) {
        return Some(idx);
    }

    // No multi-char prefix matched. If the user pressed the same letter
    // repeatedly (e.g. "ss" -> "sss"), collapse to that letter and cycle.
    let mut chars = buf.chars();
    if let Some(first) = chars.next() {
        if chars.all(|c| c == first) {
            buf.clear();
            buf.push(first);
            return next_matching(buf, current_idx);
        }
    }
    None
}

/// The filter field's id (Ctrl+Shift+P focuses it, as in Studio).
pub const PROPS_FILTER_ID: &str = "properties_filter";

/// The Properties panel's title: Studio's "Properties - Class "Name"".
pub fn panel_title(ed: &Editor) -> String {
    let inspected_idx = ed
        .game
        .play
        .as_ref()
        .filter(|p| p.mode == rustudio_engine::runtime::RunMode::Play && p.multi_window)
        .and_then(|p| p.inspected_client)
        .filter(|&i| ed.game.play.as_ref().is_some_and(|p| i < p.client_windows.len()));
    let side = ed
        .game
        .play
        .as_ref()
        .filter(|p| p.mode == rustudio_engine::runtime::RunMode::Play)
        .map(|p| {
            if let Some(idx) = inspected_idx {
                format!(" [{}]", p.client_label(idx))
            } else if p.showing == rustudio_engine::runtime::Side::Server {
                " [Server]".to_string()
            } else {
                format!(" [{}]", p.client_label(p.viewed_client))
            }
        })
        .unwrap_or_default();
    let doc = inspected_idx
        .and_then(|idx| ed.game.play.as_ref().and_then(|p| p.client_windows.get(idx)).map(|w| &w.doc))
        .unwrap_or(&ed.game.doc);
    let sel = &doc.selection;
    match sel.first().and_then(|r| doc.dom.get_by_ref(*r)) {
        Some(i) if sel.len() > 1 => format!("Properties - {} \"{}\" (+{} more){side}", i.class, i.name, sel.len() - 1),
        Some(i) => format!("Properties - {} \"{}\"{side}", i.class, i.name),
        None => format!("Properties{side}"),
    }
}

/// Expected target class for a `Variant::Ref` property (from the Studio API dump,
/// falling back to `"Instance"`).
pub fn expected_ref_class(class: &str, prop: &str) -> String {
    if prop == "Parent" {
        return "Instance".into();
    }
    rustudio_core::api::get()
        .and_then(|api| api.prop_value_class(class, prop))
        .unwrap_or("Instance")
        .to_string()
}

/// Studio's number text: up to 3 decimals, no trailing zeros.
pub fn fmt_num(f: f64) -> String {
    let s = format!("{f:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".into() } else { s.to_string() }
}

fn fmt_v3(v: Vec3) -> String {
    format!("{}, {}, {}", fmt_num(v.x as f64), fmt_num(v.y as f64), fmt_num(v.z as f64))
}

/// Parses `n` comma-separated numbers; a single number fills every
/// component (typing "0" into a Vector3 gives 0, 0, 0).
fn parse_nums(s: &str, n: usize) -> Option<Vec<f32>> {
    let p: Vec<f32> = s
        .split(',')
        .map(|x| x.trim().trim_matches(['[', ']', '{', '}']).trim())
        .filter(|x| !x.is_empty())
        .map(|x| x.parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect::<Option<_>>()?;
    match p.len() {
        1 => Some(vec![p[0]; n]),
        l if l == n => Some(p),
        _ => None,
    }
}

/// The run of non-separator characters around char index `c` (a whole
/// number like "-2840.53" in "1, -2840.53, 3").
fn word_bounds(text: &str, c: usize) -> (usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    let sep = |ch: char| ch == ',' || ch.is_whitespace();
    let c = c.min(chars.len());
    let mut a = c;
    while a > 0 && !sep(chars[a - 1]) {
        a -= 1;
    }
    let mut b = c;
    while b < chars.len() && !sep(chars[b]) {
        b += 1;
    }
    (a, b)
}

fn parse_v3(s: &str) -> Option<Vec3> {
    parse_nums(s, 3).map(|p| Vec3::new(p[0], p[1], p[2]))
}

/// The palette BrickColor closest to a colour.
pub(crate) fn nearest_brick(rgb: [u8; 3]) -> BrickColor {
    (1..=1032u16)
        .filter_map(BrickColor::from_number)
        .min_by_key(|b| {
            let c = rustudio_render::scene::brick_rgb(*b);
            (0..3).map(|i| (c[i] as i32 - rgb[i] as i32).pow(2)).sum::<i32>()
        })
        .unwrap_or(BrickColor::MediumStoneGrey)
}

/// The BrickColor whose colour this exactly is (Studio adds its name).
fn brick_name(rgb: [u8; 3]) -> Option<String> {
    (1..=1032u16)
        .filter_map(BrickColor::from_number)
        .find(|b| rustudio_render::scene::brick_rgb(*b) == rgb)
        .map(|b| b.to_string())
}

fn mul(a: &Xform, b: &Xform) -> Xform {
    Xform { pos: a.pos + a.rot * b.pos, rot: a.rot * b.rot }
}

/// The rotation after setting an Attachment's Axis (or SecondaryAxis): the
/// same rule as the Lua runtime's setter (runtime.rs). Axis becomes the X
/// axis, the old Y made perpendicular to it (the old Z when parallel);
/// SecondaryAxis keeps X and takes Y perpendicular to it, ignored when
/// parallel. Z = X × Y, and a zero vector changes nothing.
fn attachment_rot_after_axis(rot: Mat3, v: Vec3, secondary: bool) -> Mat3 {
    let (x0, y0, z0) = (rot.x_axis, rot.y_axis, rot.z_axis);
    if v.length_squared() < 1e-12 {
        rot
    } else if secondary {
        let y = v - x0 * v.dot(x0);
        if y.length_squared() < 1e-10 {
            rot
        } else {
            let y = y.normalize();
            Mat3::from_cols(x0, y, x0.cross(y))
        }
    } else {
        let x = v.normalize();
        let y = y0 - x * y0.dot(x);
        let y = if y.length_squared() < 1e-10 { z0.cross(x) } else { y };
        let y = y.normalize();
        Mat3::from_cols(x, y, x.cross(y))
    }
}

fn cf_of(v: Option<Variant>) -> Option<Xform> {
    match v? {
        Variant::CFrame(cf) => Some(Xform::from_cframe(&cf)),
        Variant::OptionalCFrame(Some(cf)) => Some(Xform::from_cframe(&cf)),
        _ => None,
    }
}

fn part_is_anchored(doc: &doc::Document, r: Ref) -> bool {
    matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)))
        || doc.class_of(r).as_deref() == Some("Terrain")
}

/// Computes `(AssemblyRootPart, any_anchored, members)` for `r`'s rigidly joined
/// assembly using Studio's tie-breaking order:
/// 1. Anchored beats unanchored
/// 2. Non-`Massless` beats `Massless` (even with higher `RootPriority` / volume)
/// 3. Higher `RootPriority`
/// 4. Larger bounding volume (tie-break by longest axis)
fn edit_assembly_info_with_links(
    doc: &doc::Document,
    r: Ref,
    links: &rustc_hash::FxHashMap<Ref, Vec<Ref>>,
) -> (Ref, bool, Vec<Ref>) {
    let members = crate::part_drag::rigid_assembly_with_links(links, &[r]);
    if part_is_anchored(doc, r) {
        return (r, true, members);
    }
    if let Some(&anc) = members.iter().find(|&&p| part_is_anchored(doc, p)) {
        return (anc, true, members);
    }
    let key = |p: Ref| {
        let s = doc::vec3_of(doc.prop(p, "Size")).unwrap_or(Vec3::ONE);
        let non_massless = !matches!(doc.prop(p, "Massless"), Some(Variant::Bool(true)));
        let priority = doc::f32_of(doc.prop(p, "RootPriority")).unwrap_or(0.0) as i32;
        (non_massless, priority, s.x * s.y * s.z, s.max_element())
    };
    let mut best = members[0];
    let mut bk = key(best);
    for &p in &members[1..] {
        let k = key(p);
        let better = (k.0, k.1) > (bk.0, bk.1)
            || (k.0, k.1) == (bk.0, bk.1)
                && (k.2 > bk.2 + 1e-6 || (k.2 - bk.2).abs() <= 1e-6 && k.3 > bk.3);
        if better {
            best = p;
            bk = k;
        }
    }
    (best, false, members)
}

/// Edit/Play-mode `Active` for joints and constraints (never called for
/// `NoCollisionConstraint`, which has no `.Active` property).
fn edit_joint_active(doc: &doc::Document, r: Ref, class: &str, playing: bool) -> bool {
    if !rustudio_core::body::joint_enabled(doc, r) {
        return false;
    }
    let in_ws = |x: Ref| doc.workspace().map_or(true, |ws| doc.is_ancestor(ws, x));
    if !in_ws(r) {
        return false;
    }
    let is_rigid = rustudio_core::body::is_rigid_joint(class)
        && (class != "AnimationConstraint"
            || !matches!(doc.prop(r, "IsKinematic"), Some(Variant::Bool(false))));
    if is_rigid {
        let Some((p0, p1)) = rustudio_core::body::joint_parts(doc, r) else {
            return false;
        };
        return p0 != p1
            && in_ws(p0)
            && in_ws(p1)
            && !(part_is_anchored(doc, p0) && part_is_anchored(doc, p1));
    }
    // Non-rigid joints (`Rotate*`) and mechanical/mover constraints stay
    // `Active = false` in Edit mode until simulated.
    if !playing {
        return false;
    }
    let att_part = |k: &str| match doc.prop(r, k) {
        Some(Variant::Ref(a)) if a.is_some() => rustudio_core::body::attachment_part(doc, a),
        _ => None,
    };
    let one_att = matches!(
        class,
        "VectorForce" | "Torque" | "LinearVelocity" | "AngularVelocity"
    ) || (matches!(class, "AlignPosition" | "AlignOrientation")
        && doc::enum_u32(doc.prop(r, "Mode")) == Some(0));
    if doc::is_a(class, "JointInstance") {
        let Some((p0, p1)) = rustudio_core::body::joint_parts(doc, r) else {
            return false;
        };
        p0 != p1 && in_ws(p0) && in_ws(p1) && !(part_is_anchored(doc, p0) && part_is_anchored(doc, p1))
    } else if one_att {
        att_part("Attachment0").is_some_and(|p0| in_ws(p0) && !part_is_anchored(doc, p0))
    } else {
        match (att_part("Attachment0"), att_part("Attachment1")) {
            (Some(p0), Some(p1)) => {
                in_ws(p0) && in_ws(p1) && !(part_is_anchored(doc, p0) && part_is_anchored(doc, p1))
            }
            _ => false,
        }
    }
}

/// Computes `CurrentAngle` (deg), `CurrentPosition`, `CurrentDistance`, and
/// `CurrentLength` directly from `Attachment0` / `Attachment1` world frames.
fn constraint_current_readout(doc: &doc::Document, r: Ref, class: &str, prop: &str) -> f32 {
    let refp = |k: &str| match doc.prop(r, k) {
        Some(Variant::Ref(x)) if x.is_some() => Some(x),
        _ => None,
    };
    let (Some(a0), Some(a1)) = (
        refp("Attachment0").and_then(|a| rustudio_core::attachment::world(doc, a, true)),
        refp("Attachment1").and_then(|a| rustudio_core::attachment::world(doc, a, true)),
    ) else {
        return 0.0;
    };
    let signed_angle = |n: Vec3, r0: Vec3, v: Vec3| -> f32 {
        let vp = v - n * n.dot(v);
        r0.cross(vp).dot(n).atan2(r0.dot(vp)).to_degrees()
    };
    match (class, prop) {
        ("HingeConstraint", "CurrentAngle") => {
            signed_angle(a0.rot.x_axis, a0.rot.y_axis, a1.rot.y_axis)
        }
        ("CylindricalConstraint", "CurrentAngle") => {
            let inc = doc::f32_of(doc.prop(r, "InclinationAngle")).unwrap_or(0.0).to_radians();
            let (s, c) = inc.sin_cos();
            let n = a0.rot.x_axis * c + a0.rot.y_axis * s;
            let r0 = a0.rot.y_axis * c - a0.rot.x_axis * s;
            signed_angle(n, r0, a1.rot.y_axis)
        }
        ("TorsionSpringConstraint", "CurrentAngle") => {
            a0.rot.y_axis.dot(a1.rot.y_axis).clamp(-1.0, 1.0).acos().to_degrees()
        }
        ("PrismaticConstraint" | "CylindricalConstraint" | "SlidingBallConstraint", "CurrentPosition") => {
            (a1.pos - a0.pos).dot(a0.rot.x_axis)
        }
        ("RodConstraint" | "RopeConstraint", "CurrentDistance")
        | ("SpringConstraint", "CurrentLength") => (a1.pos - a0.pos).length(),
        _ => 0.0,
    }
}

/// Property updates for writing `WeldConstraint.Part0` or `Part1`: keeps
/// `Part0Internal`/`Part1Internal`, `CFrame0 = p0.inverse() * p1`, and `State`
/// bit 2 (`0x4`, valid `CFrame0` flag) in sync.
fn weld_constraint_part_changes(
    doc: &doc::Document,
    r: Ref,
    prop: &str,
    new_ref: Ref,
) -> Vec<(Ref, rbx_dom_weak::Ustr, Variant)> {
    let internal = if prop == "Part0" { "Part0Internal" } else { "Part1Internal" };
    let other_prop = if prop == "Part0" { "Part1" } else { "Part0" };
    let other_ref = match doc.prop(r, other_prop) {
        Some(Variant::Ref(x)) => x,
        _ => Ref::none(),
    };
    let (p0, p1) = if prop == "Part0" { (new_ref, other_ref) } else { (other_ref, new_ref) };
    let prev_state = match doc.prop(r, "State") {
        Some(Variant::Int32(s)) => s,
        _ => 3,
    };
    let mut out = vec![
        (r, ustr(prop), Variant::Ref(new_ref)),
        (r, ustr(internal), Variant::Ref(new_ref)),
    ];
    if p0.is_some() && p1.is_some() {
        if let (Some(xf0), Some(xf1)) = (doc::xform_of(doc, p0), doc::xform_of(doc, p1)) {
            let inv = xf0.inverse();
            let rel = Xform { pos: inv.apply(xf1.pos), rot: inv.rot * xf1.rot };
            out.push((r, ustr("CFrame0"), Variant::CFrame(rel.to_cframe())));
            out.push((r, ustr("State"), Variant::Int32(prev_state | 4)));
            return out;
        }
    }
    out.push((r, ustr("State"), Variant::Int32(prev_state & !4)));
    out
}

/// A value's text as Studio shows it (None: drawn by its own widget).
fn value_text(doc: &doc::Document, v: &Variant) -> String {
    match v {
        Variant::String(s) => {
            if s.contains('\n') {
                s.replace("\r\n", " ").replace('\n', " ")
            } else {
                s.clone()
            }
        }
        Variant::Int32(i) => i.to_string(),
        Variant::Int64(i) => i.to_string(),
        Variant::Float32(f) => fmt_num(*f as f64),
        Variant::Float64(f) => fmt_num(*f),
        Variant::Vector3(v) => fmt_v3(rustudio_core::math::v3(*v)),
        Variant::Vector2(v) => format!("{}, {}", fmt_num(v.x as f64), fmt_num(v.y as f64)),
        Variant::Vector3int16(v) => format!("{}, {}, {}", v.x, v.y, v.z),
        Variant::Vector2int16(v) => format!("{}, {}", v.x, v.y),
        // Studio UDimComponentItem::toString ("%1, %2").
        Variant::UDim(u) => format!("{}, {}", fmt_num(u.scale as f64), u.offset),
        // Studio UDim2PropertyItem::toString ("{%1, %2},{%3, %4}").
        Variant::UDim2(u) => format!(
            "{{{}, {}}},{{{}, {}}}",
            fmt_num(u.x.scale as f64),
            u.x.offset,
            fmt_num(u.y.scale as f64),
            u.y.offset
        ),
        // Studio RectPropertyItem::toString ("%1, %2, %3, %4").
        Variant::Rect(r) => format!(
            "{}, {}, {}, {}",
            fmt_num(r.min.x as f64),
            fmt_num(r.min.y as f64),
            fmt_num(r.max.x as f64),
            fmt_num(r.max.y as f64)
        ),
        // Studio NumberRangePropertyItem (" %f , %f ").
        Variant::NumberRange(r) => format!("{}, {}", fmt_num(r.min as f64), fmt_num(r.max as f64)),
        // Studio NumberSequencePropertyItem::toString:
        // constant 2-point zero-envelope sequence shows the single number; else "<NumberSequence>".
        Variant::NumberSequence(s) => {
            if s.keypoints.len() == 2
                && (s.keypoints[0].value - s.keypoints[1].value).abs() < 1e-6
                && s.keypoints[0].envelope == 0.0
                && s.keypoints[1].envelope == 0.0
            {
                fmt_num(s.keypoints[0].value as f64)
            } else {
                "<NumberSequence>".to_string()
            }
        }
        // Studio ColorSequencePropertyItem::toString:
        // constant 2-point sequence shows "[r, g, b]"; else "<ColorSequence>".
        Variant::ColorSequence(s) => {
            if let Some(rgb) = color_seq_constant(s) {
                format!("[{}, {}, {}]", rgb[0], rgb[1], rgb[2])
            } else {
                "<ColorSequence>".to_string()
            }
        }
        Variant::Ref(r) => doc.dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or_default(),
        Variant::ContentId(c) => c.as_str().to_string(),
        Variant::Content(c) => c.as_uri().unwrap_or_default().to_string(),
        Variant::Font(f) => font_display_name(&f.family),
        Variant::Faces(f) => format!("{f:?}"),
        Variant::Axes(a) => format!("{a:?}"),
        Variant::UniqueId(u) => u.to_string(),
        Variant::PhysicalProperties(_) => String::new(),
        Variant::CFrame(cf) => fmt_v3(rustudio_core::math::v3(cf.position)),
        other => format!("{:?}", other.ty()),
    }
}

fn color_seq_constant(s: &ColorSequence) -> Option<[u8; 3]> {
    if s.keypoints.len() == 2 {
        let a = s.keypoints[0].color;
        let b = s.keypoints[1].color;
        if (a.r - b.r).abs() < 1e-6 && (a.g - b.g).abs() < 1e-6 && (a.b - b.b).abs() < 1e-6 {
            return Some([
                (a.r.clamp(0.0, 1.0) * 255.0).round() as u8,
                (a.g.clamp(0.0, 1.0) * 255.0).round() as u8,
                (a.b.clamp(0.0, 1.0) * 255.0).round() as u8,
            ]);
        }
    }
    None
}

fn font_display_name(family: &str) -> String {
    family.rsplit('/').next().unwrap_or(family).trim_end_matches(".json").to_string()
}

/// Built-in Studio font family names (from `<studio>/content/fonts/families/*.json`,
/// with a static fallback list of Studio's 44 built-in families).
fn studio_font_families() -> &'static Vec<String> {
    static FAMILIES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FAMILIES.get_or_init(|| {
        let mut out = Vec::new();
        if let Some(dir) = rustudio_core::default_scripts::studio_dir() {
            if let Ok(entries) = std::fs::read_dir(dir.join("content/fonts/families")) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|e| e == "json") {
                        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                            out.push(stem.to_string());
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            out = [
                "AccanthisADFStd", "AmaticSC", "Arimo", "Balthazar", "Bangers", "BuilderExtended",
                "BuilderMono", "BuilderSans", "ComicNeueAngular", "Creepster", "DenkOne", "Fondamento",
                "FredokaOne", "GrenzeGotisch", "Guru", "HighwayGothic", "Inconsolata", "IndieFlower",
                "JosefinSans", "Jura", "Kalam", "LegacyArial", "LegacyArimo", "LuckiestGuy",
                "Merriweather", "Michroma", "Montserrat", "NotoSansCJKFallback", "Nunito", "Oswald",
                "PatrickHand", "PermanentMarker", "PressStart2P", "Roboto", "RobotoCondensed",
                "RobotoMono", "RomanAntique", "Sarpanch", "SourceSansPro", "SpecialElite",
                "TitilliumWeb", "Ubuntu", "Zekton",
            ]
            .into_iter()
            .map(String::from)
            .collect();
        }
        out.sort_by_key(|s| s.to_lowercase());
        out.dedup();
        out
    })
}

/// Sub-component mutation for multi-selection edits (matches Studio's per-component
/// update in `UDimComponentItem`, `RectPropertyItem`, `FontPropertyItem`).
#[derive(Clone, Debug)]
enum SubEdit {
    Vec3(usize, f32),
    Vec2(usize, f32),
    UDimScale(f32),
    UDimOffset(i32),
    UDim2X(UDim),
    UDim2Y(UDim),
    UDim2XScale(f32),
    UDim2XOffset(i32),
    UDim2YScale(f32),
    UDim2YOffset(i32),
    RectComp(usize, f32),
    RangeMin(f32),
    RangeMax(f32),
    FontFamily(String),
    FontWeight(FontWeight),
    FontStyle(FontStyle),
}

impl SubEdit {
    fn apply(&self, old: &Variant) -> Option<Variant> {
        Some(match (self, old) {
            (SubEdit::Vec3(i, x), Variant::Vector3(v)) => {
                let mut a = [v.x, v.y, v.z];
                a[*i] = *x;
                Variant::Vector3(Vector3::new(a[0], a[1], a[2]))
            }
            (SubEdit::Vec2(i, x), Variant::Vector2(v)) => {
                let mut a = [v.x, v.y];
                a[*i] = *x;
                Variant::Vector2(Vector2::new(a[0], a[1]))
            }
            (SubEdit::UDimScale(s), Variant::UDim(u)) => Variant::UDim(UDim::new(*s, u.offset)),
            (SubEdit::UDimOffset(o), Variant::UDim(u)) => Variant::UDim(UDim::new(u.scale, *o)),
            (SubEdit::UDim2X(x), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(*x, u.y)),
            (SubEdit::UDim2Y(y), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(u.x, *y)),
            (SubEdit::UDim2XScale(s), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(UDim::new(*s, u.x.offset), u.y)),
            (SubEdit::UDim2XOffset(o), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(UDim::new(u.x.scale, *o), u.y)),
            (SubEdit::UDim2YScale(s), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(u.x, UDim::new(*s, u.y.offset))),
            (SubEdit::UDim2YOffset(o), Variant::UDim2(u)) => Variant::UDim2(UDim2::new(u.x, UDim::new(u.y.scale, *o))),
            // Studio RectPropertyItem sorts (x0, x1) and (y0, y1) so min <= max.
            (SubEdit::RectComp(i, x), Variant::Rect(r)) => {
                let mut a = [r.min.x, r.min.y, r.max.x, r.max.y];
                a[*i] = *x;
                Variant::Rect(RbxRect::new(
                    Vector2::new(a[0].min(a[2]), a[1].min(a[3])),
                    Vector2::new(a[0].max(a[2]), a[1].max(a[3])),
                ))
            }
            (SubEdit::RangeMin(m), Variant::NumberRange(r)) => Variant::NumberRange(NumberRange::new(*m, r.max.max(*m))),
            (SubEdit::RangeMax(m), Variant::NumberRange(r)) => Variant::NumberRange(NumberRange::new(r.min.min(*m), *m)),
            (SubEdit::FontFamily(fam), Variant::Font(f)) => Variant::Font(RbxFont {
                family: fam.clone(),
                weight: f.weight,
                style: f.style,
                cached_face_id: None,
            }),
            (SubEdit::FontWeight(w), Variant::Font(f)) => Variant::Font(RbxFont {
                family: f.family.clone(),
                weight: *w,
                style: f.style,
                cached_face_id: None,
            }),
            (SubEdit::FontStyle(st), Variant::Font(f)) => Variant::Font(RbxFont {
                family: f.family.clone(),
                weight: f.weight,
                style: *st,
                cached_face_id: None,
            }),
            _ => return None,
        })
    }
}

/// What the panel did this frame.
enum Edit {
    Prop(String, Variant),
    SubProp(String, SubEdit),
    CustomPhysField(usize, f32),
    Frame(Frame, Option<Vec3>, Option<Vec3>),
    FrameAxis(Frame, bool, usize, f32),
    AddTag(String),
    RemoveTag(String),
}

fn part_phys_array(doc: &doc::Document, r: Ref) -> [f32; 6] {
    let p = rustudio_physics::physics::phys_props(doc, r);
    let acoustic = match doc.prop(r, "CustomPhysicalProperties") {
        Some(Variant::PhysicalProperties(PhysicalProperties::Custom(c))) => c.acoustic_absorption(),
        _ => 1.0,
    };
    [p.density, p.friction, p.elasticity, p.friction_weight, p.elasticity_weight, acoustic]
}

fn material_variants_in_service(doc: &doc::Document) -> Vec<(String, u32)> {
    let Some(ms) = doc.find_child(doc.dom.root_ref(), "MaterialService") else {
        return Vec::new();
    };
    let mut out: Vec<(String, u32)> = doc
        .dom
        .descendants_of(ms)
        .filter(|i| i.class == "MaterialVariant" && !i.name.is_empty())
        .map(|i| {
            let base = match doc.prop(i.referent(), "BaseMaterial") {
                Some(Variant::Enum(e)) => e.to_u32(),
                Some(Variant::EnumItem(e)) => e.value,
                _ => 256, // Plastic
            };
            (i.name.clone(), base)
        })
        .collect();
    out.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()).then(a.1.cmp(&b.1)));
    out.dedup();
    out
}

struct Painter<'a> {
    ui: &'a mut egui::Ui,
    width: f32,
    x0: f32,
}

impl Painter<'_> {
    fn row_with_id(&mut self, id: egui::Id, h: f32) -> (Rect, egui::Response) {
        // Key each row by a stable ID rather than egui's auto-incrementing ID,
        // because conditional child UIs (such as `text_cell_on`'s `new_child`
        // while editing) advance `next_auto_id_salt` and would otherwise shift
        // every row below by one widget ID when closing on an outside click.
        let size = Vec2::new(self.width, h);
        let (_, r) = self.ui.allocate_space(size);
        let mut resp = self.ui.interact(r, id, Sense::click());
        resp.set_intrinsic_size(size);
        (r, resp)
    }

    fn row(&mut self, key: &str, h: f32) -> (Rect, egui::Response) {
        let id = self.ui.id().with(("prop_row", key));
        self.row_with_id(id, h)
    }

    fn band_row(&mut self, name: &str, h: f32) -> (Rect, egui::Response) {
        let id = self.ui.id().with(("prop_band", name));
        self.row_with_id(id, h)
    }
}

impl PropertiesState {
    pub fn editing_active(&self) -> bool {
        self.editing.is_some()
    }

    pub fn editing_just_opened(&self, frame_no: u64) -> bool {
        self.editing.is_some() && frame_no <= self.edit_open_frame.saturating_add(2)
    }
}

/// Ensures `PlatformOutput::ime` is populated while a property text edit is
/// active or opening. Without this:
/// 1. On the opening tap frame, `TextEdit` has not rendered yet so `o.ime` would
///    be `None`, causing `eframe` (Web) to blur `text_agent` or `egui-winit`
///    (iOS) to toggle `set_ime_allowed(false)` when switching between rows.
/// 2. On the frame the mobile keyboard opens and shrinks the Properties drawer,
///    a row near the bottom (like `Size`) can momentarily fall below the
///    `ScrollArea` clip rect before `scroll_to_rect` takes effect on the next
///    frame; `egui::TextEdit` skips setting `o.ime` when `!is_rect_visible`,
///    which immediately closes the soft keyboard (`resignFirstResponder` / `blur`).
fn ensure_ime_output(ctx: &egui::Context, rect: Rect, clip: Rect) {
    let clipped = if rect.is_positive() {
        let inter = rect.intersect(clip);
        if inter.is_positive() { inter } else { rect }
    } else {
        clip
    };
    let ime_r = if clipped.is_positive() {
        clipped
    } else {
        Rect::from_min_size(Pos2::ZERO, Vec2::splat(1.0))
    };
    ctx.output_mut(|o| {
        if o.ime.is_none() {
            o.ime = Some(egui::output::IMEOutput {
                rect: ime_r,
                cursor_rect: ime_r,
                should_interrupt_composition: false,
                purpose: egui::IMEPurpose::Normal,
            });
        }
    });
}

impl Editor {
    pub(crate) fn properties_interacting(&self) -> bool {
        self.props.editing.is_some()
            || self.props.slider_drag.is_some()
            || self.props.brick_popup.is_some()
            || self.props.color_dialog.is_some()
            || self.props.number_seq_editor.is_some()
            || self.props.color_seq_editor.is_some()
            || self.props.ref_pick.is_some()
            || self.props.enum_popup_open
    }

    pub fn properties_ui(&mut self, ui: &mut egui::Ui) {
        let inspected = self
            .game
            .play
            .as_ref()
            .filter(|p| p.multi_window)
            .and_then(|p| p.inspected_client)
            .filter(|&idx| {
                self.game
                    .play
                    .as_ref()
                    .is_some_and(|p| idx < p.client_windows.len())
            });
        if let Some(idx) = inspected {
            if let Some(p) = self.game.play.as_mut() {
                std::mem::swap(&mut self.game.doc, &mut p.client_windows[idx].doc);
            }
        }
        self.properties_ui_inner(ui);
        if let Some(idx) = inspected {
            if let Some(p) = self.game.play.as_mut() {
                if idx < p.client_windows.len() {
                    std::mem::swap(&mut self.game.doc, &mut p.client_windows[idx].doc);
                }
            }
        }
    }

    fn properties_ui_inner(&mut self, ui: &mut egui::Ui) {
        let _p = rustudio_core::bench::scope("properties_build");
        self.props.enum_popup_open = false;
        let ime_h = crate::android_bridge::ime_height_for(ui.ctx());
        self.props.ime_grew_this_frame = ime_h > self.props.last_ime_h + 1.0;
        self.props.last_ime_h = ime_h;
        // Studio: the filter field always, its shortcut in the hint; the
        // selection's class and name are in the panel's title.
        let filter_hint = if cfg!(target_os = "android") || rustudio_core::rustudio_settings::mobile_ui() {
            "Filter Properties".to_string()
        } else {
            format!("Filter Properties ({})", crate::studio_ui::shortcut_label("Ctrl+Shift+P"))
        };
        let filter_resp = ui.add(
            egui::TextEdit::singleline(&mut self.props.filter)
                .id(egui::Id::new(PROPS_FILTER_ID))
                .hint_text(filter_hint)
                .desired_width(f32::INFINITY),
        );
        if filter_resp.clicked() || filter_resp.gained_focus() {
            crate::android_bridge::show_keyboard_now();
            ensure_ime_output(ui.ctx(), filter_resp.rect, ui.clip_rect());
        } else if filter_resp.has_focus() {
            ensure_ime_output(ui.ctx(), filter_resp.rect, ui.clip_rect());
        }
        ui.add_space(2.0);
        self.props.drawn.clear();
        self.ui_rects.insert("props.panel", ui.max_rect());
        let sel = self.game.doc.selection.clone();
        let Some(&first) = sel.first() else {
            self.hud.property_rows = 0;
            return;
        };
        let Some(class) = self.game.doc.class_of(first).map(|c| c.to_string()) else {
            return;
        };
        if self.props.active_for != Some(first) {
            self.props.active_for = Some(first);
            self.props.active_row = None;
            self.props.editing = None;
            self.props.select_all_pending = false;
        }
        let can_collide = !matches!(self.game.doc.prop(first, "CanCollide"), Some(Variant::Bool(false)));
        let mut cats = self
            .props
            .cache
            .entry((class.clone(), can_collide))
            .or_insert_with(|| crate::props_layout::rows(&class, can_collide))
            .clone();
        // Multi-selection: keep only properties common to every selected class.
        if sel.len() > 1 {
            // Each distinct class once: a 1 000-part selection is a handful of classes.
            let mut classes_set: rustc_hash::FxHashSet<rbx_dom_weak::Ustr> = rustc_hash::FxHashSet::default();
            for &r in &sel {
                if let Some(inst) = self.game.doc.dom.get_by_ref(r) {
                    classes_set.insert(inst.class);
                }
            }
            let classes: Vec<&str> = classes_set.iter().map(|c| c.as_str()).collect();
            // Origin / Pivot rows stay while every selected class has them
            // (a Part with a WedgePart or MeshPart keeps them).
            let frame_kind = if class == "Camera" {
                "Camera"
            } else if doc::is_a(&class, "BasePart") {
                "BasePart"
            } else if doc::is_a(&class, "PVInstance") {
                "PVInstance"
            } else {
                class.as_str()
            };
            for cat in &mut cats {
                cat.rows.retain(|row| match row {
                    Row::Prop(n, _) => {
                        matches!(n.as_str(), "Name" | "ClassName" | "Parent" | "Archivable" | "UniqueId")
                            || classes.iter().all(|c| has_prop(c, n))
                    }
                    Row::Frame(_, _) => classes.iter().all(|c| doc::is_a(c, frame_kind)),
                });
            }
        }
        let filter = self.props.filter.trim().to_lowercase();
        let mut edits: Vec<Edit> = Vec::new();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("props_scroll")
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let width = ui.available_width();
                let x0 = ui.cursor().min.x;
                let mut p = Painter { ui, width, x0 };
                for cat in &cats {
                    let rows: Vec<&Row> = cat
                        .rows
                        .iter()
                        .filter(|r| {
                            filter.is_empty()
                                || match r {
                                    Row::Prop(n, _) => {
                                        n.to_lowercase().contains(&filter)
                                            || (n == "AudioContent"
                                                && matches!(class.as_str(), "Sound" | "AudioPlayer")
                                                && "preview".contains(&filter))
                                    }
                                    Row::Frame(l, _) => l.to_lowercase().contains(&filter),
                                }
                        })
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    let folded = filter.is_empty() && self.category_folded(cat);
                    if self.band(&mut p, &cat.name, folded, None) {
                        self.toggle_category(cat);
                    }
                    if folded {
                        continue;
                    }
                    for r in rows {
                        match r {
                            Row::Prop(name, ro) => self.prop_row(&mut p, &sel, first, &class, name, *ro, &mut edits),
                            Row::Frame(label, f) => self.frame_rows(&mut p, &sel, first, label, *f, &mut edits),
                        }
                    }
                }
                self.tags_section(&mut p, first, &mut edits);
                self.attributes_section(&mut p, first);
                if self.ui.addon_host.has_properties_sections_for(&class) {
                    let primary_id = crate::addons::doc_bridge::ref_id(first);
                    let primary_name = self
                        .game
                        .doc
                        .dom
                        .get_by_ref(first)
                        .map(|i| i.name.clone())
                        .unwrap_or_default();
                    let sel_ids: Vec<String> = sel
                        .iter()
                        .map(|&r| crate::addons::doc_bridge::ref_id(r))
                        .collect();
                    let ui = p.ui;
                    ui.add_space(4.0);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    self.ui.addon_host.render_properties_sections(
                        ui,
                        &primary_id,
                        &class,
                        &primary_name,
                        &sel_ids,
                    );
                }
            });
        self.hud.property_rows = self.props.drawn.len();
        let ctx = ui.ctx().clone();
        self.color_editors_ui(&ctx, &mut edits);
        self.apply_prop_edits(&sel, first, edits);
        self.apply_addon_doc_commands();
    }

    fn category_folded(&self, cat: &Category) -> bool {
        if cat.collapsed {
            !self.props.unfolded.contains(&cat.name)
        } else {
            self.props.folded.contains(&cat.name)
        }
    }

    fn toggle_category(&mut self, cat: &Category) {
        let set = if cat.collapsed { &mut self.props.unfolded } else { &mut self.props.folded };
        if !set.remove(&cat.name) {
            set.insert(cat.name.clone());
        }
    }

    /// A category band; returns true when it was clicked (fold / unfold).
    /// `plus`: draw Studio's "+" at the right (Tags, Attributes) and report
    /// its click through the returned flag's second meaning via `plus_hit`.
    fn band(&mut self, p: &mut Painter, name: &str, folded: bool, plus_hit: Option<&mut bool>) -> bool {
        let (r, resp) = p.band_row(name, CAT_H);
        let painter = p.ui.painter();
        painter.rect_filled(r, 0.0, band());
        let tri = Rect::from_center_size(Pos2::new(r.min.x + 10.0, r.center().y), Vec2::splat(12.0));
        rustudio_engine::ti::paint(painter, tri, if folded { "caret-right-filled" } else { "caret-down-filled" }, text());
        painter.text(
            Pos2::new(r.min.x + INDENT, r.center().y),
            egui::Align2::LEFT_CENTER,
            name,
            FontId::new(FONT, egui::FontFamily::Name("bold".into())),
            text(),
        );
        let mut clicked = resp.clicked();
        if let Some(hit) = plus_hit {
            let pr = Rect::from_center_size(Pos2::new(r.max.x - 14.0, r.center().y), Vec2::splat(14.0));
            rustudio_engine::ti::paint(p.ui.painter(), pr, "plus", text());
            if clicked && resp.interact_pointer_pos().is_some_and(|q| pr.expand(3.0).contains(q)) {
                *hit = true;
                clicked = false;
            }
        }
        let _ = p.x0;
        clicked
    }

    /// The two-column cell frame of a row: (row rect, name right edge, value rect).
    fn cells(p: &mut Painter, key: &str) -> (Rect, Rect, egui::Response) {
        let row_h = if rustudio_core::rustudio_settings::mobile_ui() { 28.0 } else { ROW_H };
        let (r, resp) = p.row(key, row_h + 1.0);
        let painter = p.ui.painter();
        let line_col = grid_line();
        painter.line_segment([Pos2::new(r.min.x, r.max.y - 0.5), Pos2::new(r.max.x, r.max.y - 0.5)], Stroke::new(1.0, line_col));
        let div = divider_x(r);
        painter.line_segment([Pos2::new(div, r.min.y), Pos2::new(div, r.max.y)], Stroke::new(1.0, line_col));
        let value = Rect::from_min_max(Pos2::new(div + 5.0, r.min.y), Pos2::new(r.max.x - 4.0, r.max.y - 1.0));
        (r, value, resp)
    }

    fn name_text(p: &mut Painter, r: Rect, depth: f32, name: &str, color: Color32, arrow: Option<bool>) {
        Self::name_text_styled(p, r, depth, name, color, arrow, false);
    }

    fn name_text_styled(p: &mut Painter, r: Rect, depth: f32, name: &str, color: Color32, arrow: Option<bool>, bold: bool) {
        let div = divider_x(r);
        let (clip, text_right) = if depth < 0.0 {
            (r, (r.max.x - LABEL_RIGHT_PAD).max(r.min.x))
        } else {
            (
                Rect::from_min_max(r.min, Pos2::new((div - 1.0).max(r.min.x), r.max.y)),
                (div - LABEL_RIGHT_PAD).max(r.min.x),
            )
        };
        let painter = p.ui.painter_at(clip);
        let x = r.min.x + INDENT + depth * 18.0;
        if let Some(open) = arrow {
            let tri = Rect::from_center_size(Pos2::new(x - 15.0, r.center().y), Vec2::splat(11.0));
            rustudio_engine::ti::paint(&painter, tri, if open { "caret-down-filled" } else { "caret-right-filled" }, color);
        }
        let font = if bold {
            FontId::new(FONT, egui::FontFamily::Name("bold".into()))
        } else {
            FontId::proportional(FONT)
        };
        let max_text_w = (text_right - x).max(0.0);
        if max_text_w > 1.0 {
            let galley = layout_elided_label(p.ui, name, font, color, max_text_w);
            let elided = galley.elided;
            let text_pos = Pos2::new(x, r.center().y - galley.size().y * 0.5);
            painter.galley(text_pos, galley, color);
            if elided
                && depth >= 0.0
                && !egui::DragAndDrop::has_any_payload(p.ui.ctx())
                && !p.ui.ctx().egui_is_using_pointer()
            {
                let name_rect = Rect::from_min_max(r.min, Pos2::new(div, r.max.y));
                if p.ui.rect_contains_pointer(name_rect) {
                    let tip_id = p.ui.id().with(("prop_name_tip", name, r.min.y.to_bits()));
                    egui::Tooltip::always_open(
                        p.ui.ctx().clone(),
                        p.ui.layer_id(),
                        tip_id,
                        egui::PopupAnchor::Pointer,
                    )
                    .gap(12.0)
                    .show(|ui| {
                        ui.label(name);
                    });
                }
            }
        }
    }

    fn value_label(p: &mut Painter, v: Rect, text: &str, color: Color32) {
        let painter = p.ui.painter_at(v);
        painter.text(Pos2::new(v.min.x, v.center().y), egui::Align2::LEFT_CENTER, text, FontId::proportional(FONT), color);
    }

    /// An editable text cell: typing replaces the shown text, Enter or
    /// leaving commits; returns the committed text.
    ///
    /// The mouse selects as Studio's edit box does, on the press rather than
    /// egui's release: a click opens the cell with everything selected, clicking
    /// inside places the caret where clicked, double-clicking picks the word or
    /// number under the pointer, triple-clicking selects the whole text, and
    /// dragging after a double-click extends word by word.
    fn text_cell(&mut self, p: &mut Painter, key: &str, v: Rect, shown: &str, ro: bool, clicked: bool) -> Option<String> {
        text_cell_on(&mut self.props, self.game.frame_no, p, key, v, shown, ro, clicked)
    }

    /// Cached undirected rigid-joint adjacency map for the current document state.
    fn cached_rigid_links(&self) -> std::rc::Rc<rustc_hash::FxHashMap<Ref, Vec<Ref>>> {
        let doc = &self.game.doc;
        let journal = doc.journal_end();
        let mut slot = self.props.rigid_links.borrow_mut();
        if let Some((doc_id, saved_journal, links)) = slot.as_mut() {
            if *doc_id == doc.id && (*saved_journal == journal || self.only_camera_motion_since(*saved_journal)) {
                *saved_journal = journal;
                return links.clone();
            }
        }
        let links = std::rc::Rc::new(crate::part_drag::build_rigid_links(doc));
        *slot = Some((doc.id, journal, links.clone()));
        links
    }

    /// True when `name` has no special computed override in `prop_value` or
    /// `Document::prop_key`, so a stored entry in `inst.properties` can be
    /// compared by reference directly without cloning or recomputing.
    fn is_plain_stored_prop(name: &str) -> bool {
        !name.ends_with("Content")
            && !matches!(
                name,
                "ClassName"
                    | "Name"
                    | "Parent"
                    | "ResizeableFaces"
                    | "ResizeIncrement"
                    | "BrickColor"
                    | "Color"
                    | "Mass"
                    | "AssemblyMass"
                    | "AssemblyRootPart"
                    | "AssemblyCenterOfMass"
                    | "Active"
                    | "CurrentAngle"
                    | "CurrentPosition"
                    | "CurrentDistance"
                    | "CurrentLength"
                    | "CurrentPhysicalProperties"
                    | "CustomPhysicalProperties"
                    | "Enabled"
                    | "Disabled"
                    | "IgnoreGuiInset"
                    | "ScreenInsets"
                    | "MaterialColors"
                    | "LightingStyle"
                    | "PrioritizeLightingQuality"
                    | "ClockTime"
                    | "TimeOfDay"
                    | "Health"
                    | "Health_XML"
                    | "PlaybackSpeed"
                    | "Pitch"
                    | "Style"
                    | "style"
                    | "Use2022Materials"
                    | "Use2022MaterialsXml"
                    | "AbsolutePosition"
                    | "AbsoluteSize"
                    | "AbsoluteRotation"
                    | "TextBounds"
                    | "TextFits"
                    | "AbsoluteCanvasSize"
                    | "AbsoluteWindowSize"
                    | "ContentText"
                    | "Image"
                    | "UniqueId"
                    | "Axis"
                    | "SecondaryAxis"
                    | "WorldAxis"
                    | "WorldSecondaryAxis"
                    | "WorldCFrame"
            )
    }

    /// Short-circuiting multi-selection mixed check without allocating a
    /// `Vec<Option<Variant>>` or per-instance class `String`s.
    fn is_prop_mixed(&self, sel: &[Ref], first_val: Option<&Variant>, name: &str) -> bool {
        if sel.len() <= 1 {
            return false;
        }
        let doc = &self.game.doc;
        match name {
            "Name" => {
                let first_name = match first_val {
                    Some(Variant::String(s)) => Some(s.as_str()),
                    _ => None,
                };
                return sel[1..].iter().any(|&r| {
                    doc.dom.get_by_ref(r).map(|i| i.name.as_str()) != first_name
                });
            }
            "ClassName" => {
                let first_cls = match first_val {
                    Some(Variant::String(s)) => Some(s.as_str()),
                    _ => None,
                };
                return sel[1..].iter().any(|&r| {
                    doc.dom.get_by_ref(r).map(|i| i.class.as_str()) != first_cls
                });
            }
            "Parent" => {
                let root = doc.dom.root_ref();
                if let Some(Variant::Ref(first_p)) = first_val {
                    return sel[1..].iter().any(|&r| {
                        doc.dom.get_by_ref(r).map(|i| i.parent()) != Some(*first_p)
                            || doc.dom.get_by_ref(r).is_some_and(|i| i.parent() == root)
                    });
                }
            }
            _ => {}
        }
        if Self::is_plain_stored_prop(name) {
            let key = doc::key(name);
            let mut last_default: Option<(rbx_dom_weak::Ustr, bool)> = None;
            for &r in &sel[1..] {
                let Some(inst) = doc.dom.get_by_ref(r) else {
                    let other = self.prop_value(r, "", name);
                    if !opt_variant_eq(first_val, other.as_ref()) {
                        return true;
                    }
                    continue;
                };
                let cls = inst.class;
                if matches!(
                    cls.as_str(),
                    "BodyColors" | "UICorner" | "MaterialService" | "Sound" | "AudioPlayer"
                ) || (cls == "Model" && name == "WorldPivot")
                {
                    let other = self.prop_value(r, cls.as_str(), name);
                    if !opt_variant_eq(first_val, other.as_ref()) {
                        return true;
                    }
                    continue;
                }
                if let Some(v) = inst.properties.get(&key) {
                    if !first_val.is_some_and(|fv| variant_eq(fv, v)) {
                        return true;
                    }
                } else {
                    let default_matches = match last_default {
                        Some((c, m)) if c == cls => m,
                        _ => {
                            let other = self.prop_value(r, cls.as_str(), name);
                            let m = opt_variant_eq(first_val, other.as_ref());
                            last_default = Some((cls, m));
                            m
                        }
                    };
                    if !default_matches {
                        return true;
                    }
                }
            }
            return false;
        }
        sel[1..].iter().any(|&r| {
            let cls = doc.dom.get_by_ref(r).map_or("", |i| i.class.as_str());
            let other = self.prop_value(r, cls, name);
            !opt_variant_eq(first_val, other.as_ref())
        })
    }

    /// Short-circuiting predicate over `sel[1..]`'s property values (used only
    /// for expanded composite rows such as Vector3 / UDim2 / Rect / Font).
    fn any_sel_other(&self, sel: &[Ref], name: &str, mut pred: impl FnMut(Option<&Variant>) -> bool) -> bool {
        if sel.len() <= 1 {
            return false;
        }
        let doc = &self.game.doc;
        let plain = Self::is_plain_stored_prop(name);
        let key = plain.then(|| doc::key(name));
        for &r in &sel[1..] {
            let Some(inst) = doc.dom.get_by_ref(r) else {
                let other = self.prop_value(r, "", name);
                if pred(other.as_ref()) {
                    return true;
                }
                continue;
            };
            let cls = inst.class.as_str();
            if let Some(k) = key {
                if !matches!(cls, "BodyColors" | "UICorner" | "MaterialService" | "Sound" | "AudioPlayer")
                    && !(cls == "Model" && name == "WorldPivot")
                {
                    if let Some(v) = inst.properties.get(&k) {
                        if pred(Some(v)) {
                            return true;
                        }
                        continue;
                    }
                }
            }
            let other = self.prop_value(r, cls, name);
            if pred(other.as_ref()) {
                return true;
            }
        }
        false
    }

    /// Computes `(scale_mixed, offset_mixed)` for a `UDim` or one axis of a `UDim2`
    /// across `sel[1..]` with early exit once both components are known mixed.
    fn udim_mixed(&self, sel: &[Ref], name: &str, u: UDim, axis: Option<bool>) -> (bool, bool) {
        if sel.len() <= 1 {
            return (false, false);
        }
        let mut scale_mixed = false;
        let mut offset_mixed = false;
        let _ = self.any_sel_other(sel, name, |o| {
            let other = match (axis, o) {
                (Some(is_y), Some(Variant::UDim2(u2))) => Some(if is_y { u2.y } else { u2.x }),
                (None, Some(Variant::UDim(u1))) => Some(*u1),
                _ => None,
            };
            if let Some(o) = other {
                if (o.scale - u.scale).abs() > 1e-5 {
                    scale_mixed = true;
                }
                if o.offset != u.offset {
                    offset_mixed = true;
                }
            }
            scale_mixed && offset_mixed
        });
        (scale_mixed, offset_mixed)
    }

    fn prop_value(&self, r: Ref, class: &str, name: &str) -> Option<Variant> {
        let parent_is_root = self.game.doc.dom.get_by_ref(r).is_some_and(|i| i.parent() == self.game.doc.dom.root_ref());
        match name {
            "FieldOfView" if class == "Camera" && self.edit_camera() == Some(r) => Some(Variant::Float32(self.game.cam.fov_deg)),
            "ClassName" => Some(Variant::String(class.to_string())),
            "Name" => self.game.doc.dom.get_by_ref(r).map(|i| Variant::String(i.name.clone())),
            "Parent" if parent_is_root => Some(Variant::String(self.game.doc.title.clone())),
            "Parent" => self.game.doc.dom.get_by_ref(r).map(|i| Variant::Ref(i.parent())),
            // A Part resizes on every face by whole studs (Studio: "Right, Top,
            // Back, Left, Bottom, Front", 1).
            "ResizeableFaces" if self.game.doc.prop(r, name).is_none() => {
                Some(Variant::String("Right, Top, Back, Left, Bottom, Front".into()))
            }
            "ResizeIncrement" if self.game.doc.prop(r, name).is_none() => Some(Variant::Int32(1)),
            // A part keeps only Color; its BrickColor is the nearest palette
            // colour (Studio shows both).
            "BrickColor" => self.game.doc.prop(r, name).or_else(|| match self.game.doc.prop(r, "Color") {
                Some(Variant::Color3uint8(c)) => Some(Variant::BrickColor(nearest_brick([c.r, c.g, c.b]))),
                _ => None,
            }),
            // A part's assembly mass facts, computed across its rigidly joined
            // assembly (`Weld`, `Snap`, `Glue`, `Motor*`, `WeldConstraint`,
            // `RigidConstraint`, kinematic `AnimationConstraint`).
            "Mass" | "AssemblyMass" | "AssemblyRootPart" | "AssemblyCenterOfMass" if doc::is_a(class, "BasePart") => {
                let doc = &self.game.doc;
                let links = self.cached_rigid_links();
                if !links.contains_key(&r) {
                    return Some(match name {
                        "Mass" => Variant::Float32(rustudio_physics::physics::part_mass(doc, r).mass),
                        "AssemblyRootPart" => Variant::Ref(r),
                        "AssemblyMass" => {
                            if part_is_anchored(doc, r) {
                                Variant::String("inf".into())
                            } else {
                                Variant::Float32(rustudio_physics::physics::part_mass(doc, r).mass)
                            }
                        }
                        _ => {
                            let pm = rustudio_physics::physics::part_mass(doc, r);
                            let xf = rustudio_render::scene::xform_of(doc, r)
                                .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                            Variant::Vector3(rustudio_core::math::rv3(xf.apply(pm.com)))
                        }
                    });
                }
                let (root, any_anchored, members) = edit_assembly_info_with_links(doc, r, &links);
                let eff_mass = |p: Ref| -> f32 {
                    let massless = matches!(doc.prop(p, "Massless"), Some(Variant::Bool(true)));
                    if massless && p != root && !part_is_anchored(doc, p) {
                        0.0
                    } else {
                        rustudio_physics::physics::part_mass(doc, p).mass
                    }
                };
                Some(match name {
                    "Mass" => Variant::Float32(eff_mass(r)),
                    "AssemblyRootPart" => Variant::Ref(root),
                    "AssemblyMass" if any_anchored => Variant::String("inf".into()),
                    "AssemblyMass" => {
                        let total: f32 = members.iter().map(|&p| eff_mass(p)).sum();
                        Variant::Float32(total)
                    }
                    _ => {
                        let mut total_m = 0.0f32;
                        let mut weighted = Vec3::ZERO;
                        for &p in &members {
                            let pm = rustudio_physics::physics::part_mass(doc, p);
                            let em = eff_mass(p);
                            if em > 0.0 {
                                let xf = rustudio_render::scene::xform_of(doc, p)
                                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                                weighted += xf.apply(pm.com) * em;
                                total_m += em;
                            }
                        }
                        let com = if total_m > 0.0 {
                            weighted / total_m
                        } else {
                            rustudio_render::scene::xform_of(doc, root)
                                .map(|x| x.pos)
                                .unwrap_or_default()
                        };
                        Variant::Vector3(rustudio_core::math::rv3(com))
                    }
                })
            }
            // Constraint & rigid joint `Active` readout (NoCollisionConstraint has no `.Active`).
            "Active"
                if class != "NoCollisionConstraint"
                    && (rustudio_core::body::is_rigid_joint(class)
                        || doc::is_a(class, "JointInstance")
                        || doc::is_a(class, "Constraint")) =>
            {
                let doc = &self.game.doc;
                let playing = self.game.play.is_some();
                Some(Variant::Bool(edit_joint_active(doc, r, class, playing)))
            }
            // Constraint `CurrentAngle`, `CurrentPosition`, `CurrentDistance`, `CurrentLength`.
            "CurrentAngle" | "CurrentPosition" | "CurrentDistance" | "CurrentLength"
                if doc::is_a(class, "Constraint") =>
            {
                Some(Variant::Float32(constraint_current_readout(&self.game.doc, r, class, name)))
            }
            // Studio shows PhysicalProperties as a checkbox: Current is always
            // ticked (greyed), Custom is ticked when set.
            "CurrentPhysicalProperties" => Some(Variant::Bool(true)),
            // A script runs unless Disabled or Enabled = false (as Play reads it).
            "Enabled" if doc::is_a(class, "BaseScript") => Some(Variant::Bool(
                !matches!(self.game.doc.prop(r, "Disabled"), Some(Variant::Bool(true)))
                    && !matches!(self.game.doc.prop(r, "Enabled"), Some(Variant::Bool(false))),
            )),
            // GUI computed layout properties from the live GUI pass (GuiBox).
            "AbsolutePosition" if doc::is_a(class, "GuiBase2d") => {
                let pos = self.game.gui.layout.get(&r).map(|b| b.pos).unwrap_or([0.0, 0.0]);
                Some(Variant::Vector2(Vector2::new(pos[0], pos[1])))
            }
            "AbsoluteSize" if doc::is_a(class, "GuiBase2d") => {
                if let Some(b) = self.game.gui.layout.get(&r) {
                    Some(Variant::Vector2(Vector2::new(b.size[0], b.size[1])))
                } else if doc::is_a(class, "LayerCollector") {
                    let s = self.game.viewport_rect.size();
                    Some(Variant::Vector2(Vector2::new(s.x.round(), s.y.round())))
                } else {
                    Some(Variant::Vector2(Vector2::new(0.0, 0.0)))
                }
            }
            "AbsoluteRotation" if doc::is_a(class, "GuiBase2d") => {
                let rot = self.game.gui.layout.get(&r).map(|b| b.rot).unwrap_or(0.0);
                Some(Variant::Float32(rot))
            }
            "TextBounds" if doc::is_a(class, "GuiObject") => {
                let tb = self.game.gui.layout.get(&r).and_then(|b| b.text).unwrap_or([0.0, 0.0]);
                Some(Variant::Vector2(Vector2::new(tb[0], tb[1])))
            }
            "TextFits" if doc::is_a(class, "GuiObject") => {
                let fits = self.game.gui.layout.get(&r).map(|b| b.text_fits).unwrap_or(true);
                Some(Variant::Bool(fits))
            }
            "AbsoluteCanvasSize" if doc::is_a(class, "ScrollingFrame") => {
                let sz = self.game.gui.layout.get(&r).and_then(|b| b.canvas).unwrap_or([0.0, 0.0]);
                Some(Variant::Vector2(Vector2::new(sz[0], sz[1])))
            }
            "AbsoluteWindowSize" if doc::is_a(class, "ScrollingFrame") => {
                let sz = self.game.gui.layout.get(&r).and_then(|b| b.window).unwrap_or([0.0, 0.0]);
                Some(Variant::Vector2(Vector2::new(sz[0], sz[1])))
            }
            "ContentText" if matches!(class, "TextLabel" | "TextButton" | "TextBox") => {
                let text = match self.game.doc.prop(r, "Text") {
                    Some(Variant::String(s)) => s,
                    _ => String::new(),
                };
                let rich = matches!(self.game.doc.prop(r, "RichText"), Some(Variant::Bool(true)));
                Some(Variant::String(if rich { strip_rich_tags(&text) } else { text }))
            }
            // Image / ImageContent twin fallback on ImageLabel / ImageButton.
            "Image" | "ImageContent" if matches!(class, "ImageLabel" | "ImageButton") => {
                let read = |prop: &str| match self.game.doc.prop(r, prop) {
                    Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
                    Some(Variant::ContentId(c)) => c.as_str().to_string(),
                    Some(Variant::String(s)) => s,
                    _ => String::new(),
                };
                let primary = read(name);
                let uri = if !primary.is_empty() {
                    primary
                } else {
                    read(if name == "ImageContent" { "Image" } else { "ImageContent" })
                };
                if name == "ImageContent" {
                    Some(Variant::Content(rbx_dom_weak::types::Content::from(uri)))
                } else {
                    Some(Variant::ContentId(uri.into()))
                }
            }
            // Every instance has a UniqueId in Studio; one not saved yet shows
            // its session id.
            "UniqueId"
                if match self.game.doc.prop(r, name) {
                    Some(Variant::UniqueId(u)) => u.to_string().bytes().all(|c| c == b'0'),
                    other => other.is_none(),
                } =>
            {
                Some(Variant::String(format!("{r}")))
            }
            "CustomPhysicalProperties" => Some(Variant::Bool(matches!(
                self.game.doc.prop(r, name),
                Some(Variant::PhysicalProperties(PhysicalProperties::Custom(_)))
            ))),
            "AudioContent" if matches!(class, "Sound" | "AudioPlayer") => {
                let read = |prop: &str| match self.game.doc.prop(r, prop) {
                    Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
                    Some(Variant::ContentId(c)) => c.as_str().to_string(),
                    Some(Variant::String(s)) => s,
                    _ => String::new(),
                };
                let uri = read("AudioContent");
                let uri = if !uri.trim().is_empty() {
                    uri
                } else {
                    read(if class == "Sound" { "SoundId" } else { "Asset" })
                };
                Some(Variant::Content(rbx_dom_weak::types::Content::from(uri)))
            }
            // An Attachment's axes come from its CFrame: Axis is the local X
            // axis, SecondaryAxis the local Y. The World forms apply the
            // parent part's frame (and any Bones above it). Nothing stores
            // them as separate properties, so reading them from the document
            // would show zero.
            "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis" if doc::is_a(class, "Attachment") => {
                let doc = &self.game.doc;
                let world = name.starts_with("World");
                let xf = if world {
                    rustudio_core::attachment::world(doc, r, false)?
                } else {
                    rustudio_core::attachment::local(doc, r, false)
                };
                let axis = if name.ends_with("SecondaryAxis") { xf.rot.y_axis } else { xf.rot.x_axis };
                Some(Variant::Vector3(rustudio_core::math::rv3(axis)))
            }
            // WorldCFrame is computed from the attachment's CFrame and its
            // parent part, so it moves with the part and is never a stored
            // property. (The row itself is a Position / Orientation frame;
            // this covers reads outside the row, such as multi-selection.)
            "WorldCFrame" if doc::is_a(class, "Attachment") => {
                rustudio_core::attachment::world(&self.game.doc, r, false).map(|xf| Variant::CFrame(xf.to_cframe()))
            }
            "Use2022Materials" if class == "MaterialService" => {
                let on = self
                    .game
                    .doc
                    .dom
                    .get_by_ref(r)
                    .and_then(|inst| {
                        ["Use2022Materials", "Use2022MaterialsXml"].iter().find_map(|k| match inst.properties.get(&ustr(k)) {
                            Some(Variant::Bool(b)) => Some(*b),
                            _ => None,
                        })
                    })
                    .unwrap_or(false);
                Some(Variant::Bool(on))
            }
            _ if class == "MaterialService" && name.ends_with("Name") => {
                self.game.doc.prop(r, name).or_else(|| Some(Variant::String(String::new())))
            }
            _ if matches!(class, "Sound" | "AudioPlayer") && self.live_sound_prop(r, name).is_some() => {
                self.live_sound_prop(r, name)
            }
            _ => self.game.doc.prop(r, name).or_else(|| typed_empty(class, name)),
        }
    }

    fn prop_row(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, class: &str, name: &str, ro_api: bool, edits: &mut Vec<Edit>) {
        let audio_content_row = name == "AudioContent" && matches!(class, "Sound" | "AudioPlayer");
        let audio_folded = self.props.open_rows.contains("fold:AudioContent");
        let open = self.props.open_rows.contains(name);
        let (r, v, resp) = Self::cells(p, name);
        self.props.row_rects.insert(name.to_string(), r);
        self.props.drawn.push(name.to_string());
        let is_active = self.props.active_row.as_deref() == Some(name);
        // Cull scrolled-out closed rows before reading/comparing property values
        // across large multi-selections; layout height, `row_rects`, and `drawn`
        // stay identical.
        let clip = p.ui.clip_rect();
        if (r.max.y < clip.min.y - 2.0 || r.min.y > clip.max.y + 2.0)
            && !open
            && !is_active
            && !audio_content_row
            && !resp.clicked()
            && self.props.editing.as_ref().is_none_or(|(k, _)| k != name)
            && self.props.slider_drag.as_ref().is_none_or(|s| s.prop != name)
            && !egui::Popup::is_any_open(p.ui.ctx())
        {
            return;
        }
        let parent_is_root = self.game.doc.dom.get_by_ref(first).is_some_and(|i| i.parent() == self.game.doc.dom.root_ref());
        let value = self.prop_value(first, class, name);
        let mixed = self.is_prop_mixed(sel, value.as_ref(), name);
        let ro = ro_api
            || matches!(name, "ClassName" | "UniqueId" | "IsInSandbox")
            || (name == "Parent" && parent_is_root);
        let color = if ro { read_only() } else { text() };
        let bold = value
            .as_ref()
            .is_some_and(|v| mixed || is_non_default(class, name, v, ro));
        let vec_like = matches!(
            value,
            Some(Variant::Vector3(_))
                | Some(Variant::Vector2(_))
                | Some(Variant::UDim(_))
                | Some(Variant::UDim2(_))
                | Some(Variant::Rect(_))
                | Some(Variant::NumberRange(_))
                | Some(Variant::Font(_))
        );
        if is_active {
            // Studio's selected row: the name cell in the selection blue.
            let div = divider_x(r);
            p.ui.painter().rect_filled(Rect::from_min_max(r.min, Pos2::new(div, r.max.y - 1.0)), 0.0, row_sel());
        }
        let custom_set = name == "CustomPhysicalProperties" && matches!(value, Some(Variant::Bool(true)));
        let phys_expandable = custom_set || name == "CurrentPhysicalProperties";
        let arrow = if audio_content_row {
            Some(!audio_folded)
        } else if phys_expandable {
            Some(open)
        } else {
            vec_like
                .then_some(open)
                .or((matches!(value, Some(Variant::Faces(_))) || name == "ResizeableFaces").then_some(false))
        };
        let name_color = if is_active { row_sel_fg(color) } else { color };
        Self::name_text_styled(p, r, 0.0, name, name_color, arrow, bold);
        let on_name = resp.interact_pointer_pos().is_some_and(|q| q.x < v.min.x);
        if resp.clicked() && on_name {
            if audio_content_row {
                if !self.props.open_rows.remove("fold:AudioContent") {
                    self.props.open_rows.insert("fold:AudioContent".to_string());
                }
            } else if vec_like || phys_expandable {
                if !self.props.open_rows.remove(name) {
                    self.props.open_rows.insert(name.to_string());
                }
            }
        }
        let clicked_value = resp.clicked() && !on_name;
        let Some(value) = value else {
            return;
        };
        match &value {
            Variant::Bool(b) => {
                let br = Rect::from_min_size(Pos2::new(v.min.x + 2.0, v.center().y - 7.0), Vec2::splat(14.0));
                let painter = p.ui.painter();
                if mixed {
                    // Studio tri-state indeterminate checkbox when multi-selected values differ.
                    painter.rect_filled(br, 2.0, if ro { read_only() } else { rustudio_engine::theme::text_dim() });
                    let dash = Rect::from_center_size(br.center(), Vec2::new(8.0, 2.0));
                    painter.rect_filled(dash, 0.5, rustudio_engine::theme::panel());
                } else if *b {
                    painter.rect_filled(br, 2.0, if ro { read_only() } else { rustudio_engine::theme::text() });
                    rustudio_engine::ti::paint(painter, br.shrink(1.0), "check", rustudio_engine::theme::panel());
                } else {
                    painter.rect_filled(br, 2.0, box_off());
                    if !is_dark_theme() {
                        painter.rect_stroke(br, 2.0, Stroke::new(1.0, rustudio_engine::theme::divider()), egui::StrokeKind::Inside);
                    }
                }
                if clicked_value && !ro {
                    let next = if mixed { true } else { !*b };
                    if name == "CustomPhysicalProperties" && next {
                        self.props.open_rows.insert(name.to_string());
                    }
                    edits.push(Edit::Prop(name.to_string(), Variant::Bool(next)));
                }
                if phys_expandable && open {
                    const FIELDS: &[(&str, f32, f32)] = &[
                        ("Density", 0.01, 100.0),
                        ("Friction", 0.0, 2.0),
                        ("Elasticity", 0.0, 1.0),
                        ("FrictionWeight", 0.0, 100.0),
                        ("ElasticityWeight", 0.0, 100.0),
                        ("AcousticAbsorption", 0.0, 1.0),
                    ];
                    let vals: Vec<[f32; 6]> = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart")))
                        .map(|r| part_phys_array(&self.game.doc, r))
                        .collect();
                    let sub_ro = ro || name == "CurrentPhysicalProperties";
                    let sub_col = if sub_ro { read_only() } else { text() };
                    for (idx, &(label, lo, hi)) in FIELDS.iter().enumerate() {
                        let key = format!("{name}.{label}");
                        let (sr, sv, sresp) = Self::cells(p, &key);
                        Self::name_text(p, sr, 1.0, label, sub_col, None);
                        let first_v = vals.first().map(|a| a[idx]).unwrap_or(0.0);
                        let field_mixed = vals.len() > 1
                            && vals.iter().skip(1).any(|a| (a[idx] - first_v).abs() > 1e-4);
                        let shown = if field_mixed { String::new() } else { fmt_num(first_v as f64) };
                        let on_sub_val = sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                        if let Some(t) = self.text_cell(p, &key, sv, &shown, sub_ro, sresp.clicked() && on_sub_val && !sub_ro) {
                            if let Ok(parsed) = t.trim().parse::<f32>() {
                                if parsed.is_finite() {
                                    edits.push(Edit::CustomPhysField(idx, parsed.clamp(lo, hi)));
                                }
                            }
                        }
                    }
                }
            }
            Variant::Color3(_) | Variant::Color3uint8(_) | Variant::BrickColor(_) => {
                let (rgb, label) = match &value {
                    Variant::Color3(c) => {
                        let rgb = [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8];
                        (rgb, None)
                    }
                    Variant::Color3uint8(c) => ([c.r, c.g, c.b], None),
                    Variant::BrickColor(b) => (rustudio_render::scene::brick_rgb(*b), Some(b.to_string())),
                    _ => unreachable!(),
                };
                let sw = Rect::from_min_size(Pos2::new(v.min.x + 2.0, v.center().y - 6.0), Vec2::splat(12.0));
                p.ui.painter().rect_filled(sw, 1.0, if mixed { box_off() } else { Color32::from_rgb(rgb[0], rgb[1], rgb[2]) });
                p.ui.painter().rect_stroke(sw, 1.0, Stroke::new(1.0, band()), egui::StrokeKind::Inside);
                let text = if mixed {
                    String::new()
                } else {
                    match label {
                        Some(n) => n,
                        None => {
                            let base = format!("[{}, {}, {}]", rgb[0], rgb[1], rgb[2]);
                            // A part's Color names its BrickColor when it is one (captured).
                            match brick_name(rgb).filter(|_| name == "Color") {
                                Some(n) => format!("{base} ({n})"),
                                None => base,
                            }
                        }
                    }
                };
                let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, v.min.y), v.max);
                self.ui_rects.insert(if matches!(value, Variant::BrickColor(_)) { "props.brickcolor" } else { "props.color" }, v);
                if ro {
                    Self::value_label(p, tv, &text, color);
                } else if matches!(value, Variant::BrickColor(_)) {
                    // Studio's palette popup (crate::color_editors).
                    Self::value_label(p, tv, &text, color);
                    if clicked_value {
                        self.props.brick_popup = Some(crate::color_editors::BrickPopup {
                            prop: name.to_string(),
                            origin: v.left_bottom() + Vec2::new(0.0, 1.0),
                            opened_frame: self.game.frame_no,
                            hovered: None,
                        });
                    }
                } else {
                    // The swatch opens Studio's Select Color dialog; the text
                    // edits "r, g, b" (as Studio's row editor does).
                    let on_swatch = resp.interact_pointer_pos().is_some_and(|q| q.x < tv.min.x);
                    if clicked_value && on_swatch {
                        self.open_color_dialog(name, rgb);
                    }
                    let plain = if mixed { String::new() } else { format!("{}, {}, {}", rgb[0], rgb[1], rgb[2]) };
                    let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
                    if !editing {
                        Self::value_label(p, tv, &text, color);
                    }
                    if let Some(t) = self.text_cell(p, name, if editing { tv } else { Rect::NOTHING }, &plain, false, clicked_value && !on_swatch) {
                        if let Some(n) = parse_nums(&t, 3) {
                            let c = [n[0].clamp(0.0, 255.0) as u8, n[1].clamp(0.0, 255.0) as u8, n[2].clamp(0.0, 255.0) as u8];
                            edits.push(Edit::Prop(name.to_string(), color_variant(&value, c)));
                        }
                    }
                }
            }
            Variant::ColorSequence(seq) => {
                // Studio ColorSequencePropertyItem: swatch/gradient + "[r, g, b]" or "<ColorSequence>".
                let sw = Rect::from_min_size(Pos2::new(v.min.x + 2.0, v.center().y - 6.0), Vec2::new(24.0, 12.0));
                if mixed || seq.keypoints.is_empty() {
                    p.ui.painter().rect_filled(sw, 1.0, box_off());
                } else if seq.keypoints.len() == 1 {
                    let c = seq.keypoints[0].color;
                    let c32 = Color32::from_rgb((c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8);
                    p.ui.painter().rect_filled(sw, 1.0, c32);
                } else {
                    // Paint gradient preview strip across the swatch.
                    let mut mesh = egui::Mesh::default();
                    for w in seq.keypoints.windows(2) {
                        let (a, b) = (&w[0], &w[1]);
                        let x0 = sw.min.x + a.time.clamp(0.0, 1.0) * sw.width();
                        let x1 = sw.min.x + b.time.clamp(0.0, 1.0) * sw.width();
                        let ca = Color32::from_rgb((a.color.r * 255.0).round() as u8, (a.color.g * 255.0).round() as u8, (a.color.b * 255.0).round() as u8);
                        let cb = Color32::from_rgb((b.color.r * 255.0).round() as u8, (b.color.g * 255.0).round() as u8, (b.color.b * 255.0).round() as u8);
                        let base = mesh.vertices.len() as u32;
                        mesh.vertices.push(egui::epaint::Vertex { pos: Pos2::new(x0, sw.min.y), uv: egui::epaint::WHITE_UV, color: ca });
                        mesh.vertices.push(egui::epaint::Vertex { pos: Pos2::new(x1, sw.min.y), uv: egui::epaint::WHITE_UV, color: cb });
                        mesh.vertices.push(egui::epaint::Vertex { pos: Pos2::new(x1, sw.max.y), uv: egui::epaint::WHITE_UV, color: cb });
                        mesh.vertices.push(egui::epaint::Vertex { pos: Pos2::new(x0, sw.max.y), uv: egui::epaint::WHITE_UV, color: ca });
                        mesh.add_triangle(base, base + 1, base + 2);
                        mesh.add_triangle(base, base + 2, base + 3);
                    }
                    p.ui.painter().add(egui::Shape::mesh(mesh));
                }
                p.ui.painter().rect_stroke(sw, 1.0, Stroke::new(1.0, band()), egui::StrokeKind::Inside);
                let text = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                if ro {
                    let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, v.min.y), v.max);
                    Self::value_label(p, tv, &text, color);
                } else {
                    let mobile = rustudio_core::rustudio_settings::mobile_ui();
                    let btn_w = if mobile { 32.0 } else { 20.0 };
                    let has_btn = v.width() > if mobile { 68.0 } else { 56.0 };
                    let (text_max_x, btn_clicked) = if has_btn {
                        let btn_r = Rect::from_min_max(
                            Pos2::new(v.max.x - btn_w, v.min.y + 1.0),
                            Pos2::new(v.max.x - 1.0, v.max.y - 1.0),
                        );
                        let btn_resp = p.ui.interact(btn_r, egui::Id::new(("color_seq_editor_btn", name)), Sense::click());
                        let bg = if btn_resp.hovered() || btn_resp.is_pointer_button_down_on() {
                            dropdown_bg(true)
                        } else {
                            dropdown_bg(false)
                        };
                        p.ui.painter().rect_filled(btn_r, if mobile { 4.0 } else { 2.0 }, bg);
                        p.ui.painter().text(
                            btn_r.center(),
                            egui::Align2::CENTER_CENTER,
                            "...",
                            FontId::proportional(FONT),
                            crate::properties::text(),
                        );
                        let clicked = btn_resp.on_hover_text("Open ColorSequence Editor").clicked();
                        (btn_r.min.x - 2.0, clicked)
                    } else {
                        (v.max.x, false)
                    };
                    let tv = Rect::from_min_max(Pos2::new(sw.max.x + 6.0, v.min.y), Pos2::new(text_max_x.max(sw.max.x + 6.0), v.max.y));
                    let on_swatch = resp.interact_pointer_pos().is_some_and(|q| q.x < tv.min.x);
                    let on_btn = has_btn && resp.interact_pointer_pos().is_some_and(|q| q.x >= tv.max.x);
                    if btn_clicked || (clicked_value && (on_swatch || on_btn)) {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.open_color_sequence_editor(sel, name);
                    }
                    let plain = if mixed {
                        String::new()
                    } else if let Some(c) = color_seq_constant(seq) {
                        format!("{}, {}, {}", c[0], c[1], c[2])
                    } else {
                        text.clone()
                    };
                    let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
                    if !editing {
                        Self::value_label(p, tv, &text, color);
                    }
                    if let Some(t) = self.text_cell(p, name, if editing { tv } else { Rect::NOTHING }, &plain, false, clicked_value && !on_swatch && !btn_clicked && !on_btn) {
                        if let Some(nv) = parse_like(&value, &t) {
                            edits.push(Edit::Prop(name.to_string(), nv));
                        }
                    }
                }
            }
            Variant::Enum(_) | Variant::EnumItem(_) => {
                let (ty, cur) = match &value {
                    Variant::Enum(e) => (enum_type_of(class, name), e.to_u32()),
                    Variant::EnumItem(e) => (Some(e.ty.clone()), e.value),
                    _ => unreachable!(),
                };
                let items: Vec<(String, u32)> = ty
                    .as_deref()
                    .and_then(|t| doc::db().enums.get(t))
                    .map(|e| {
                        let mut v: Vec<(String, u32)> = e.items.iter().map(|(k, v)| (k.to_string(), *v)).collect();
                        v.sort_by_key(|(_, n)| *n);
                        v
                    })
                    .unwrap_or_default();
                let cur_name = if mixed {
                    String::new()
                } else {
                    items.iter().find(|(_, n)| *n == cur).map(|(k, _)| k.clone()).unwrap_or_else(|| cur.to_string())
                };
                Self::value_label(p, v, &cur_name, color);
                if !ro {
                    let id = egui::Id::new(("enum_popup", name));
                    if clicked_value {
                        egui::Popup::open_id(p.ui.ctx(), id);
                        self.props.enum_type_popup = Some(id);
                        self.props.enum_type_buf.clear();
                        self.props.enum_type_at = None;
                    }
                    let mut picked = None;
                    let mut scroll_to_sel = clicked_value;
                    let is_open = egui::Popup::is_id_open(p.ui.ctx(), id);
                    if is_open {
                        self.props.enum_popup_open = true;
                        if self.props.enum_type_popup != Some(id) {
                            self.props.enum_type_popup = Some(id);
                            self.props.enum_type_buf.clear();
                            self.props.enum_type_at = None;
                        }
                        if !items.is_empty() {
                            let cur_idx = if mixed {
                                None
                            } else {
                                items.iter().position(|(_, n)| *n == cur)
                            };
                            let (now, typed, arrow_delta, close_key) = p.ui.ctx().input(|i| {
                                let mods_clear = !i.modifiers.ctrl && !i.modifiers.command && !i.modifiers.alt;
                                let mut typed = String::new();
                                if mods_clear {
                                    for ev in &i.events {
                                        if let egui::Event::Text(s) = ev {
                                            typed.push_str(s);
                                        }
                                    }
                                }
                                let delta: i32 = if i.key_pressed(egui::Key::ArrowDown) {
                                    1
                                } else if i.key_pressed(egui::Key::ArrowUp) {
                                    -1
                                } else {
                                    0
                                };
                                let close = i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Escape);
                                (i.time, typed, delta, close)
                            });
                            if close_key {
                                egui::Popup::close_id(p.ui.ctx(), id);
                                self.props.enum_type_buf.clear();
                                self.props.enum_type_at = None;
                            } else if arrow_delta != 0 {
                                let len = items.len() as i32;
                                let next_idx = match cur_idx {
                                    Some(i) => (i as i32 + arrow_delta).rem_euclid(len) as usize,
                                    None if arrow_delta > 0 => 0,
                                    None => items.len() - 1,
                                };
                                picked = Some(items[next_idx].1);
                                scroll_to_sel = true;
                                self.props.enum_type_buf.clear();
                                self.props.enum_type_at = None;
                            } else if !typed.is_empty() {
                                if let Some(idx) = enum_typeahead_step(
                                    &items,
                                    cur_idx,
                                    &mut self.props.enum_type_buf,
                                    &mut self.props.enum_type_at,
                                    now,
                                    &typed,
                                ) {
                                    picked = Some(items[idx].1);
                                    scroll_to_sel = true;
                                }
                            }
                        }
                    } else if self.props.enum_type_popup == Some(id) {
                        self.props.enum_type_popup = None;
                        self.props.enum_type_buf.clear();
                        self.props.enum_type_at = None;
                    }
                    let effective_cur = picked.unwrap_or(cur);
                    let effective_mixed = mixed && picked.is_none();
                    // Studio's enum list: as wide as the value cell, compact
                    // rows, scrollbar on the right edge, ~12 rows tall.
                    const ITEM_H: f32 = 19.0;
                    let width = v.width().max(120.0);
                    egui::Popup::new(id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                        .kind(egui::PopupKind::Menu)
                        .open_memory(None)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                        .width(width)
                        .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                        .show(|ui| {
                            ui.set_width(width - 4.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            egui::ScrollArea::vertical()
                                .max_height(ITEM_H * 12.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for (k, n) in &items {
                                        let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                        let is_sel = !effective_mixed && *n == effective_cur;
                                        if is_sel || resp.hovered() {
                                            let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                            ui.painter().rect_filled(r, 0.0, bg);
                                        }
                                        let fg = if is_sel { row_sel_fg(text()) } else { text() };
                                        ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, k, FontId::proportional(FONT), fg);
                                        if is_sel && scroll_to_sel {
                                            resp.scroll_to_me(Some(egui::Align::Center));
                                        }
                                        if resp.clicked() {
                                            picked = Some(*n);
                                        }
                                    }
                                });
                        });
                    if let Some(n) = picked.filter(|n| mixed || *n != cur) {
                        edits.push(Edit::Prop(name.to_string(), Variant::Enum(Enum::from_u32(n))));
                    }
                }
            }
            Variant::Vector3(v3) => {
                let g = rustudio_core::math::v3(*v3);
                let shown = if mixed { String::new() } else { fmt_v3(g) };
                if let Some(t) = self.text_cell(p, name, v, &shown, ro, clicked_value) {
                    if let Some(n) = parse_v3(&t) {
                        edits.push(Edit::Prop(name.to_string(), Variant::Vector3(rustudio_core::math::rv3(n))));
                    }
                }
                if open {
                    for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
                        let key = format!("{name}.{axis}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, axis, color, None);
                        let comp_mixed = self.any_sel_other(sel, name, |o| match o {
                            Some(Variant::Vector3(other)) => ([other.x, other.y, other.z][i] - g[i]).abs() > 1e-5,
                            _ => true,
                        });
                        let comp_shown = if comp_mixed { String::new() } else { fmt_num(g[i] as f64) };
                        let on_sub_val = resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell(p, &key, vv, &comp_shown, ro, resp.clicked() && on_sub_val && !ro) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                if x.is_finite() {
                                    edits.push(Edit::SubProp(name.to_string(), SubEdit::Vec3(i, x)));
                                }
                            }
                        }
                    }
                }
            }
            // Studio Vector2PropertyItem: "x, y", opening to X and Y.
            Variant::Vector2(v2) => {
                let comps = [v2.x, v2.y];
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                if let Some(t) = self.text_cell(p, name, v, &shown, ro, clicked_value && !ro) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (i, axis) in ["X", "Y"].iter().enumerate() {
                        let key = format!("{name}.{axis}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, axis, color, None);
                        let comp_mixed = self.any_sel_other(sel, name, |o| match o {
                            Some(Variant::Vector2(other)) => ([other.x, other.y][i] - comps[i]).abs() > 1e-5,
                            _ => true,
                        });
                        let comp_shown = if comp_mixed { String::new() } else { fmt_num(comps[i] as f64) };
                        let on_sub_val = resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell(p, &key, vv, &comp_shown, ro, resp.clicked() && on_sub_val && !ro) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                if x.is_finite() {
                                    edits.push(Edit::SubProp(name.to_string(), SubEdit::Vec2(i, x)));
                                }
                            }
                        }
                    }
                }
            }
            // Studio's UDim2 row: "{xs, xo},{ys, yo}", opening to X and Y,
            // each opening to Scale and Offset.
            Variant::UDim2(u) => {
                let u = *u;
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                if let Some(t) = self.text_cell(p, name, v, &shown, ro, clicked_value && !ro) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (is_y, axis, part) in [(false, "X", u.x), (true, "Y", u.y)] {
                        let key = format!("{name}.{axis}");
                        let mixed_pair = self.udim_mixed(sel, name, part, Some(is_y));
                        if let Some(sub) = self.udim_rows(p, &key, axis, 1.0, part, mixed_pair, ro, color) {
                            let se = match (is_y, sub) {
                                (false, UDimSubEdit::Whole(n)) => SubEdit::UDim2X(n),
                                (true, UDimSubEdit::Whole(n)) => SubEdit::UDim2Y(n),
                                (false, UDimSubEdit::Scale(s)) => SubEdit::UDim2XScale(s),
                                (true, UDimSubEdit::Scale(s)) => SubEdit::UDim2YScale(s),
                                (false, UDimSubEdit::Offset(o)) => SubEdit::UDim2XOffset(o),
                                (true, UDimSubEdit::Offset(o)) => SubEdit::UDim2YOffset(o),
                            };
                            edits.push(Edit::SubProp(name.to_string(), se));
                        }
                    }
                }
            }
            Variant::UDim(u) => {
                let u = *u;
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                if let Some(t) = self.text_cell(p, name, v, &shown, ro, clicked_value && !ro) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    let mixed_pair = self.udim_mixed(sel, name, u, None);
                    if let Some(sub) = self.udim_parts(p, name, 1.0, u, mixed_pair, ro, color) {
                        match sub {
                            UDimSubEdit::Scale(s) => edits.push(Edit::SubProp(name.to_string(), SubEdit::UDimScale(s))),
                            UDimSubEdit::Offset(o) => edits.push(Edit::SubProp(name.to_string(), SubEdit::UDimOffset(o))),
                            UDimSubEdit::Whole(n) => edits.push(Edit::Prop(name.to_string(), Variant::UDim(n))),
                        }
                    }
                }
            }
            // Studio RectPropertyItem: "x0, y0, x1, y1", opening to X0, Y0, X1, Y1.
            Variant::Rect(rc) => {
                let comps = [rc.min.x, rc.min.y, rc.max.x, rc.max.y];
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                let has_9slice_btn = name == "SliceCenter" && !ro && v.width() > 36.0;
                let (text_v, btn_clicked) = if has_9slice_btn {
                    let btn_r = Rect::from_min_max(
                        Pos2::new(v.max.x - 20.0, v.min.y + 1.0),
                        Pos2::new(v.max.x - 1.0, v.max.y - 1.0),
                    );
                    let resp = p.ui.interact(btn_r, egui::Id::new(("slice_editor_btn", name)), Sense::click());
                    let bg = if resp.hovered() {
                        dropdown_bg(true)
                    } else {
                        dropdown_bg(false)
                    };
                    p.ui.painter().rect_filled(btn_r, 2.0, bg);
                    p.ui.painter().text(
                        btn_r.center(),
                        egui::Align2::CENTER_CENTER,
                        "…",
                        FontId::proportional(FONT),
                        text(),
                    );
                    let clicked = resp.on_hover_text("Open 9-Slice Editor").clicked();
                    (Rect::from_min_max(v.min, Pos2::new(btn_r.min.x - 2.0, v.max.y)), clicked)
                } else {
                    (v, false)
                };
                if btn_clicked {
                    if self.action_state("nine_slice_editor").1 != Some(true) {
                        self.trigger_capability("nine_slice_editor");
                    }
                }
                if let Some(t) = self.text_cell(p, name, text_v, &shown, ro, clicked_value && !btn_clicked && !ro) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (i, label) in ["X0", "Y0", "X1", "Y1"].iter().enumerate() {
                        let key = format!("{name}.{label}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, label, color, None);
                        let comp_mixed = self.any_sel_other(sel, name, |o| match o {
                            Some(Variant::Rect(other)) => ([other.min.x, other.min.y, other.max.x, other.max.y][i] - comps[i]).abs() > 1e-5,
                            _ => true,
                        });
                        let comp_shown = if comp_mixed { String::new() } else { fmt_num(comps[i] as f64) };
                        let on_sub_val = resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell(p, &key, vv, &comp_shown, ro, resp.clicked() && on_sub_val && !ro) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                edits.push(Edit::SubProp(name.to_string(), SubEdit::RectComp(i, x)));
                            }
                        }
                    }
                }
            }
            // Studio NumberRangePropertyItem: "min, max", opening to Min and Max.
            Variant::NumberRange(nr) => {
                let nr = *nr;
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                if let Some(t) = self.text_cell(p, name, v, &shown, ro, clicked_value && !ro) {
                    if let Some(nv) = parse_like(&value, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
                if open {
                    for (is_max, label, cur_v) in [(false, "Min", nr.min), (true, "Max", nr.max)] {
                        let key = format!("{name}.{label}");
                        let (r, vv, resp) = Self::cells(p, &key);
                        Self::name_text(p, r, 1.0, label, color, None);
                        let comp_mixed = self.any_sel_other(sel, name, |o| match o {
                            Some(Variant::NumberRange(other)) => ((if is_max { other.max } else { other.min }) - cur_v).abs() > 1e-5,
                            _ => true,
                        });
                        let comp_shown = if comp_mixed { String::new() } else { fmt_num(cur_v as f64) };
                        let on_sub_val = resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
                        if let Some(t) = self.text_cell(p, &key, vv, &comp_shown, ro, resp.clicked() && on_sub_val && !ro) {
                            if let Ok(x) = t.trim().parse::<f32>() {
                                let se = if is_max { SubEdit::RangeMax(x) } else { SubEdit::RangeMin(x) };
                                edits.push(Edit::SubProp(name.to_string(), se));
                            }
                        }
                    }
                }
            }
            // NumberSequence property: inline single/two-number text input plus
            // right-aligned `...` button opening the curve editor.
            Variant::NumberSequence(_) => {
                let shown = if mixed { String::new() } else { value_text(&self.game.doc, &value) };
                let mobile = rustudio_core::rustudio_settings::mobile_ui();
                let btn_w = if mobile { 32.0 } else { 20.0 };
                let has_btn = !ro && v.width() > if mobile { 48.0 } else { 36.0 };
                let (text_v, btn_clicked) = if has_btn {
                    let btn_r = Rect::from_min_max(
                        Pos2::new(v.max.x - btn_w, v.min.y + 1.0),
                        Pos2::new(v.max.x - 1.0, v.max.y - 1.0),
                    );
                    let btn_resp = p.ui.interact(btn_r, egui::Id::new(("number_seq_editor_btn", name)), Sense::click());
                    let bg = if btn_resp.hovered() || btn_resp.is_pointer_button_down_on() {
                        dropdown_bg(true)
                    } else {
                        dropdown_bg(false)
                    };
                    p.ui.painter().rect_filled(btn_r, if mobile { 4.0 } else { 2.0 }, bg);
                    p.ui.painter().text(
                        btn_r.center(),
                        egui::Align2::CENTER_CENTER,
                        "...",
                        FontId::proportional(FONT),
                        text(),
                    );
                    let clicked = btn_resp.on_hover_text("Open NumberSequence Editor").clicked();
                    (Rect::from_min_max(v.min, Pos2::new(btn_r.min.x - 2.0, v.max.y)), clicked)
                } else {
                    (v, false)
                };
                let on_btn = has_btn && resp.interact_pointer_pos().is_some_and(|q| q.x >= text_v.max.x);
                if btn_clicked || (clicked_value && on_btn) {
                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                    self.open_number_sequence_editor(sel, name);
                }
                if let Some(t) = self.text_cell(p, name, text_v, &shown, ro, clicked_value && !btn_clicked && !on_btn && !ro) {
                    if let Some(Variant::NumberSequence(mut ns)) = parse_like(&value, &t) {
                        let bounds = crate::number_sequence_editor::NumberSequenceBounds::for_property(class, name);
                        for kp in &mut ns.keypoints {
                            kp.value = bounds.clamp_value(kp.value);
                            kp.envelope = bounds.clamp_envelope(kp.value, kp.envelope);
                        }
                        edits.push(Edit::Prop(name.to_string(), Variant::NumberSequence(ns)));
                    }
                }
            }
            // Studio FontPropertyItem: family picker, opening to Weight and Style.
            Variant::Font(f) => {
                let f = f.clone();
                let fam_mixed = self.any_sel_other(sel, name, |o| match o {
                    Some(Variant::Font(other)) => other.family != f.family,
                    _ => true,
                });
                let cur_fam = font_display_name(&f.family);
                Self::value_label(p, v, if fam_mixed { "" } else { &cur_fam }, color);
                if !ro {
                    let id = egui::Id::new(("font_family_popup", name));
                    if clicked_value {
                        egui::Popup::open_id(p.ui.ctx(), id);
                    }
                    let families = studio_font_families();
                    let mut picked: Option<String> = None;
                    const ITEM_H: f32 = 19.0;
                    let width = v.width().max(150.0);
                    egui::Popup::new(id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                        .kind(egui::PopupKind::Menu)
                        .open_memory(None)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                        .width(width)
                        .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                        .show(|ui| {
                            ui.set_width(width - 4.0);
                            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                            egui::ScrollArea::vertical()
                                .max_height(ITEM_H * 12.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for fam in families {
                                        let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                        let is_sel = !fam_mixed && *fam == cur_fam;
                                        if is_sel || resp.hovered() {
                                            let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                            ui.painter().rect_filled(r, 0.0, bg);
                                        }
                                        let fg = if is_sel { row_sel_fg(text()) } else { text() };
                                        ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, fam, FontId::proportional(FONT), fg);
                                        if is_sel && clicked_value {
                                            resp.scroll_to_me(Some(egui::Align::Center));
                                        }
                                        if resp.clicked() {
                                            picked = Some(fam.clone());
                                        }
                                    }
                                });
                        });
                    if let Some(fam) = picked {
                        let uri = format!("rbxasset://fonts/families/{fam}.json");
                        if fam_mixed || uri != f.family {
                            edits.push(Edit::SubProp(name.to_string(), SubEdit::FontFamily(uri)));
                        }
                    }
                }
                if open {
                    // Weight sub-row
                    let w_key = format!("{name}.Weight");
                    let (wr, wv, wresp) = Self::cells(p, &w_key);
                    Self::name_text(p, wr, 1.0, "Weight", color, None);
                    let w_mixed = self.any_sel_other(sel, name, |o| match o {
                        Some(Variant::Font(other)) => other.weight != f.weight,
                        _ => true,
                    });
                    const WEIGHTS: &[(&str, FontWeight)] = &[
                        ("Thin", FontWeight::Thin),
                        ("ExtraLight", FontWeight::ExtraLight),
                        ("Light", FontWeight::Light),
                        ("Regular", FontWeight::Regular),
                        ("Medium", FontWeight::Medium),
                        ("SemiBold", FontWeight::SemiBold),
                        ("Bold", FontWeight::Bold),
                        ("ExtraBold", FontWeight::ExtraBold),
                        ("Heavy", FontWeight::Heavy),
                    ];
                    let w_label = if w_mixed { "" } else { WEIGHTS.iter().find(|(_, w)| *w == f.weight).map(|(l, _)| *l).unwrap_or("Regular") };
                    Self::value_label(p, wv, w_label, color);
                    let on_w_val = wresp.interact_pointer_pos().is_some_and(|q| q.x >= wv.min.x);
                    if !ro {
                        let wid = egui::Id::new(("font_weight_popup", name));
                        if wresp.clicked() && on_w_val {
                            egui::Popup::open_id(p.ui.ctx(), wid);
                        }
                        let mut picked_w = None;
                        const ITEM_H: f32 = 19.0;
                        let width = wv.width().max(110.0);
                        egui::Popup::new(wid, p.ui.ctx().clone(), egui::PopupAnchor::Position(wv.left_bottom()), p.ui.layer_id())
                            .kind(egui::PopupKind::Menu)
                            .open_memory(None)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                            .width(width)
                            .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                            .show(|ui| {
                                ui.set_width(width - 4.0);
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                for (lbl, w) in WEIGHTS {
                                    let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                    let is_sel = !w_mixed && *w == f.weight;
                                    if is_sel || resp.hovered() {
                                        let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                        ui.painter().rect_filled(r, 0.0, bg);
                                    }
                                    let fg = if is_sel { row_sel_fg(text()) } else { text() };
                                    ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, *lbl, FontId::proportional(FONT), fg);
                                    if resp.clicked() {
                                        picked_w = Some(*w);
                                    }
                                }
                            });
                        if let Some(w) = picked_w.filter(|w| w_mixed || *w != f.weight) {
                            edits.push(Edit::SubProp(name.to_string(), SubEdit::FontWeight(w)));
                        }
                    }

                    // Style sub-row
                    let s_key = format!("{name}.Style");
                    let (sr, sv, sresp) = Self::cells(p, &s_key);
                    Self::name_text(p, sr, 1.0, "Style", color, None);
                    let s_mixed = self.any_sel_other(sel, name, |o| match o {
                        Some(Variant::Font(other)) => other.style != f.style,
                        _ => true,
                    });
                    const STYLES: &[(&str, FontStyle)] = &[("Normal", FontStyle::Normal), ("Italic", FontStyle::Italic)];
                    let s_label = if s_mixed { "" } else { STYLES.iter().find(|(_, s)| *s == f.style).map(|(l, _)| *l).unwrap_or("Normal") };
                    Self::value_label(p, sv, s_label, color);
                    let on_s_val = sresp.interact_pointer_pos().is_some_and(|q| q.x >= sv.min.x);
                    if !ro {
                        let sid = egui::Id::new(("font_style_popup", name));
                        if sresp.clicked() && on_s_val {
                            egui::Popup::open_id(p.ui.ctx(), sid);
                        }
                        let mut picked_s = None;
                        const ITEM_H: f32 = 19.0;
                        let width = sv.width().max(100.0);
                        egui::Popup::new(sid, p.ui.ctx().clone(), egui::PopupAnchor::Position(sv.left_bottom()), p.ui.layer_id())
                            .kind(egui::PopupKind::Menu)
                            .open_memory(None)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                            .width(width)
                            .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                            .show(|ui| {
                                ui.set_width(width - 4.0);
                                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                                for (lbl, st) in STYLES {
                                    let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                    let is_sel = !s_mixed && *st == f.style;
                                    if is_sel || resp.hovered() {
                                        let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                        ui.painter().rect_filled(r, 0.0, bg);
                                    }
                                    let fg = if is_sel { row_sel_fg(text()) } else { text() };
                                    ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, *lbl, FontId::proportional(FONT), fg);
                                    if resp.clicked() {
                                        picked_s = Some(*st);
                                    }
                                }
                            });
                        if let Some(st) = picked_s.filter(|st| s_mixed || *st != f.style) {
                            edits.push(Edit::SubProp(name.to_string(), SubEdit::FontStyle(st)));
                        }
                    }
                }
            }
            Variant::Tags(_) | Variant::Attributes(_) => {}
            Variant::Ref(cur) => {
                let picking_this = self.props.ref_pick.as_ref().is_some_and(|pk| pk.prop == name);
                let expected = expected_ref_class(class, name);
                let dragging_any = egui::DragAndDrop::has_any_payload(p.ui.ctx());
                let mut dnd_valid: Option<bool> = None;
                if !ro {
                    if let Some(payload) = resp.dnd_hover_payload::<crate::explorer::DragRefs>() {
                        let valid = payload.0.len() == 1
                            && self.ref_value_accepts(name, sel, &expected, payload.0[0]);
                        dnd_valid = Some(valid);
                        if valid {
                            p.ui.painter().rect_filled(v, 2.0, rustudio_engine::theme::select_bg());
                            p.ui.painter().rect_stroke(
                                v,
                                2.0,
                                egui::Stroke::new(1.0, rustudio_engine::theme::select()),
                                egui::StrokeKind::Inside,
                            );
                            p.ui.ctx().set_cursor_icon(egui::CursorIcon::Copy);
                        } else {
                            p.ui.painter().rect_stroke(
                                v,
                                2.0,
                                egui::Stroke::new(1.0, rustudio_engine::theme::error()),
                                egui::StrokeKind::Inside,
                            );
                            p.ui.ctx().set_cursor_icon(egui::CursorIcon::NotAllowed);
                        }
                        if let Some(dropped) = resp.dnd_release_payload::<crate::explorer::DragRefs>() {
                            if dropped.0.len() == 1
                                && self.ref_value_accepts(name, sel, &expected, dropped.0[0])
                            {
                                self.props.ref_pick = None;
                                edits.push(Edit::Prop(name.to_string(), Variant::Ref(dropped.0[0])));
                            } else if dropped.0.len() != 1 {
                                self.warn(format!("{name} expects a single {expected}"));
                            } else {
                                let got = self
                                    .game
                                    .doc
                                    .class_of(dropped.0[0])
                                    .unwrap_or_else(|| ustr("Instance"));
                                if name == "Parent" && doc::is_a(&got, &expected) {
                                    self.warn("Cannot parent an instance to itself or its descendant");
                                } else {
                                    self.warn(format!("{name} expects {expected} (got {got})"));
                                }
                            }
                        }
                    }
                }
                if picking_this && dnd_valid.is_none() {
                    p.ui.painter().rect_filled(v, 2.0, rustudio_engine::theme::select_bg());
                    p.ui.painter().rect_stroke(v, 2.0, egui::Stroke::new(1.0, rustudio_engine::theme::select()), egui::StrokeKind::Inside);
                }
                let can_clear = !ro && !dragging_any && name != "Parent" && (mixed || cur.is_some());
                let (label_v, clear_clicked) = if can_clear && v.width() > 36.0 {
                    let btn_r = Rect::from_min_max(
                        Pos2::new(v.max.x - 18.0, v.min.y + 1.0),
                        Pos2::new(v.max.x - 1.0, v.max.y - 1.0),
                    );
                    let cresp = p.ui.interact(btn_r, egui::Id::new(("ref_clear", name)), Sense::click());
                    let fg = if cresp.hovered() { text() } else { read_only() };
                    p.ui.painter().text(
                        btn_r.center(),
                        egui::Align2::CENTER_CENTER,
                        "×",
                        FontId::proportional(FONT),
                        fg,
                    );
                    let clicked = cresp.on_hover_text("Clear reference (set to nil)").clicked();
                    (Rect::from_min_max(v.min, Pos2::new(btn_r.min.x - 2.0, v.max.y)), clicked)
                } else {
                    (v, false)
                };
                if clear_clicked {
                    if picking_this {
                        self.props.ref_pick = None;
                    }
                    edits.push(Edit::Prop(name.to_string(), Variant::Ref(Ref::none())));
                } else {
                    let label = if picking_this {
                        format!("Pick {expected}…")
                    } else if mixed {
                        String::new()
                    } else {
                        value_text(&self.game.doc, &value)
                    };
                    let text_col = if picking_this || dnd_valid == Some(true) {
                        if is_dark_theme() { Color32::from_rgb(180, 215, 255) } else { rustudio_engine::theme::accent() }
                    } else {
                        color
                    };
                    Self::value_label(p, label_v, &label, text_col);
                    if !ro && clicked_value {
                        if picking_this {
                            self.props.ref_pick = None;
                        } else {
                            self.props.ref_pick = Some(RefPick {
                                prop: name.to_string(),
                                targets: sel.to_vec(),
                                expected_class: expected,
                            });
                        }
                    }
                    if picking_this {
                        if p.ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.props.ref_pick = None;
                        } else if name != "Parent"
                            && p.ui.input(|i| i.key_pressed(egui::Key::Backspace) || i.key_pressed(egui::Key::Delete))
                        {
                            self.props.ref_pick = None;
                            edits.push(Edit::Prop(name.to_string(), Variant::Ref(Ref::none())));
                        }
                    }
                }
            }
            Variant::String(cur_s)
                if !ro
                    && ((name == "MaterialVariant" && doc::is_a(class, "BasePart"))
                        || (class == "MaterialService"
                            && name.ends_with("Name")
                            && doc::enum_item_value("Material", name.strip_suffix("Name").unwrap_or("")).is_some())) =>
            {
                let is_part_mv = name == "MaterialVariant" && doc::is_a(class, "BasePart");
                let target_mat: u32 = if is_part_mv {
                    match self.game.doc.prop(first, "Material") {
                        Some(Variant::Enum(e)) => e.to_u32(),
                        Some(Variant::EnumItem(e)) => e.value,
                        _ => 256, // Plastic
                    }
                } else {
                    doc::enum_item_value("Material", name.strip_suffix("Name").unwrap_or("")).unwrap_or(256)
                };
                let all_variants = material_variants_in_service(&self.game.doc);
                let matching: Vec<(String, u32)> = all_variants
                    .iter()
                    .filter(|(_, bm)| *bm == target_mat)
                    .cloned()
                    .collect();
                let others: Vec<(String, u32)> = if is_part_mv {
                    all_variants
                        .iter()
                        .filter(|(_, bm)| *bm != target_mat)
                        .cloned()
                        .collect()
                } else {
                    Vec::new()
                };
                let shown = if mixed { "" } else { cur_s.as_str() };
                Self::value_label(p, v, shown, color);
                let id = egui::Id::new(("mat_variant_popup", name));
                if clicked_value {
                    egui::Popup::open_id(p.ui.ctx(), id);
                }
                if egui::Popup::is_id_open(p.ui.ctx(), id) {
                    self.props.enum_popup_open = true;
                }
                let mut picked: Option<(String, Option<u32>)> = None;
                const ITEM_H: f32 = 19.0;
                let width = v.width().max(160.0);
                egui::Popup::new(id, p.ui.ctx().clone(), egui::PopupAnchor::Position(v.left_bottom()), p.ui.layer_id())
                    .kind(egui::PopupKind::Menu)
                    .open_memory(None)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                    .width(width)
                    .frame(egui::Frame::popup(p.ui.style()).inner_margin(egui::Margin::same(2)).corner_radius(0))
                    .show(|ui| {
                        ui.set_width(width - 4.0);
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                        egui::ScrollArea::vertical()
                            .max_height(ITEM_H * 12.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                // Clear / Default option
                                let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                let is_sel = !mixed && cur_s.is_empty();
                                if is_sel || resp.hovered() {
                                    let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                    ui.painter().rect_filled(r, 0.0, bg);
                                }
                                let fg = if is_sel { row_sel_fg(read_only()) } else { read_only() };
                                ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, "(None)", FontId::proportional(FONT), fg);
                                if resp.clicked() {
                                    picked = Some((String::new(), None));
                                }
                                for (vname, _) in &matching {
                                    let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                    let is_sel = !mixed && cur_s == vname;
                                    if is_sel || resp.hovered() {
                                        let bg = if is_sel { row_sel() } else { rustudio_engine::theme::panel_alt() };
                                        ui.painter().rect_filled(r, 0.0, bg);
                                    }
                                    let fg = if is_sel { row_sel_fg(text()) } else { text() };
                                    ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, vname, FontId::proportional(FONT), fg);
                                    if resp.clicked() {
                                        picked = Some((vname.clone(), None));
                                    }
                                }
                                if !others.is_empty() {
                                    ui.separator();
                                    for (vname, bm) in &others {
                                        let bm_name = doc::enum_item_name("Material", *bm).unwrap_or_else(|| bm.to_string());
                                        let lbl = format!("{vname} ({bm_name})");
                                        let (r, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::click());
                                        if resp.hovered() {
                                            ui.painter().rect_filled(r, 0.0, rustudio_engine::theme::panel_alt());
                                        }
                                        ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, &lbl, FontId::proportional(FONT), text());
                                        if resp.clicked() {
                                            picked = Some((vname.clone(), Some(*bm)));
                                        }
                                    }
                                }
                                if matching.is_empty() && others.is_empty() {
                                    let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ITEM_H), Sense::hover());
                                    ui.painter().text(Pos2::new(r.min.x + 6.0, r.center().y), egui::Align2::LEFT_CENTER, "No MaterialVariants in MaterialService", FontId::proportional(FONT - 1.0), read_only());
                                }
                            });
                    });
                if let Some((vname, switch_mat)) = picked {
                    if let Some(bm) = switch_mat {
                        edits.push(Edit::Prop("Material".to_string(), Variant::Enum(Enum::from_u32(bm))));
                    }
                    if mixed || vname != *cur_s || switch_mat.is_some() {
                        edits.push(Edit::Prop(name.to_string(), Variant::String(vname)));
                    }
                }
            }
            other if !ro && number_of(other).is_some() && crate::prop_slider::spec_for(class, name).is_some() => {
                let spec = crate::prop_slider::spec_for(class, name).unwrap_or(crate::prop_slider::SliderSpec { min: 0.0, max: 1.0, ticks: 20.0, square: false });
                self.slider_cell(p, name, other, mixed, spec, v, &resp, clicked_value, edits);
            }
            other => {
                // For String properties, preserve full text (including newlines) when editing.
                let display = if mixed { String::new() } else { value_text(&self.game.doc, other) };
                let edit_initial = if mixed {
                    String::new()
                } else if let Variant::String(s) = other {
                    s.clone()
                } else {
                    display.clone()
                };
                let editable = !ro
                    && matches!(
                        other,
                        Variant::String(_)
                            | Variant::Int32(_)
                            | Variant::Int64(_)
                            | Variant::Float32(_)
                            | Variant::Float64(_)
                            | Variant::Vector2int16(_)
                            | Variant::Vector3int16(_)
                            | Variant::ContentId(_)
                            | Variant::Content(_)
                    );
                let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
                if !editing && matches!(other, Variant::String(_)) {
                    Self::value_label(p, v, &display, if ro { read_only() } else { text() });
                    if let Some(t) = self.text_cell(p, name, Rect::NOTHING, &edit_initial, ro, clicked_value && editable) {
                        if let Some(nv) = parse_like(other, &t) {
                            edits.push(Edit::Prop(name.to_string(), nv));
                        }
                    }
                } else if let Some(t) = self.text_cell(p, name, v, &edit_initial, ro, clicked_value && editable) {
                    if let Some(nv) = parse_like(other, &t) {
                        edits.push(Edit::Prop(name.to_string(), nv));
                    }
                }
            }
        }
        if audio_content_row && !audio_folded && self.game.doc.selection.len() == 1 {
            self.audio_preview_row(p, first);
        }
    }

    /// A UDim sub-row (`X` / `Y` of a UDim2) that opens to Scale and Offset.
    #[allow(clippy::too_many_arguments)]
    fn udim_rows(&mut self, p: &mut Painter, key: &str, label: &str, depth: f32, u: UDim, mixed_pair: (bool, bool), ro: bool, color: Color32) -> Option<UDimSubEdit> {
        let open = self.props.open_rows.contains(key);
        let (r, vv, resp) = Self::cells(p, key);
        Self::name_text(p, r, depth, label, color, Some(open));
        let on_name = resp.interact_pointer_pos().is_some_and(|q| q.x < vv.min.x);
        if resp.clicked() && on_name && !self.props.open_rows.remove(key) {
            self.props.open_rows.insert(key.to_string());
        }
        let u_mixed = mixed_pair.0 || mixed_pair.1;
        let shown = if u_mixed { String::new() } else { value_text(&self.game.doc, &Variant::UDim(u)) };
        let mut out = None;
        if let Some(t) = self.text_cell(p, key, vv, &shown, ro, resp.clicked() && !on_name && !ro) {
            if let Some(Variant::UDim(n)) = parse_like(&Variant::UDim(u), &t) {
                out = Some(UDimSubEdit::Whole(n));
            }
        }
        if open {
            out = self.udim_parts(p, key, depth + 1.0, u, mixed_pair, ro, color).or(out);
        }
        out
    }

    /// The `Scale` and `Offset` rows under a UDim.
    #[allow(clippy::too_many_arguments)]
    fn udim_parts(&mut self, p: &mut Painter, key: &str, depth: f32, u: UDim, mixed_pair: (bool, bool), ro: bool, color: Color32) -> Option<UDimSubEdit> {
        let mut out = None;
        for (i, label) in ["Scale", "Offset"].iter().enumerate() {
            let k = format!("{key}.{label}");
            let (r, vv, resp) = Self::cells(p, &k);
            Self::name_text(p, r, depth, label, color, None);
            let comp_mixed = if i == 0 { mixed_pair.0 } else { mixed_pair.1 };
            let shown = if comp_mixed {
                String::new()
            } else if i == 0 {
                fmt_num(u.scale as f64)
            } else {
                u.offset.to_string()
            };
            let on_val = resp.interact_pointer_pos().is_some_and(|q| q.x >= vv.min.x);
            if let Some(t) = self.text_cell(p, &k, vv, &shown, ro, resp.clicked() && on_val && !ro) {
                if let Ok(x) = t.trim().parse::<f64>() {
                    out = Some(if i == 0 { UDimSubEdit::Scale(x as f32) } else { UDimSubEdit::Offset(x.round() as i32) });
                }
            }
        }
        out
    }

    /// Studio 0.748's indented `Preview` child row under `Asset -> AudioContent`
    /// for `Sound` and `AudioPlayer`: green Play / yellow Pause toggle button +
    /// interactive horizontal scrubber track (`0 .. TimeLength`).
    fn audio_preview_row(&mut self, p: &mut Painter, r: Ref) {
        let (row_rect, v, _) = Self::cells(p, "AudioContent.Preview");
        self.props.row_rects.insert("Preview".to_string(), row_rect);
        Self::name_text(p, row_rect, 1.0, "Preview", text(), None);
        self.props.drawn.push("Preview".to_string());

        let edit = self.game.play.is_none();
        let (playing, pos, len) = self.game.edit_audio.preview_state(r);
        let btn = Rect::from_min_size(Pos2::new(v.min.x + 1.0, v.center().y - 9.0), Vec2::splat(18.0));
        let slider = Rect::from_min_max(Pos2::new(btn.max.x + 6.0, v.min.y + 1.0), Pos2::new(v.max.x, v.max.y - 1.0));
        self.ui_rects.insert("props.audio_preview_btn", btn);
        self.ui_rects.insert("props.audio_preview_slider", slider);

        let btn_resp = p.ui.interact(
            btn,
            p.ui.id().with(("audio_preview_btn", r)),
            if edit { Sense::click() } else { Sense::hover() },
        );
        let painter = p.ui.painter().clone();
        if edit && btn_resp.hovered() {
            painter.rect_filled(btn, 2.0, rustudio_engine::theme::panel_alt());
        }
        if playing {
            // Studio 0.748 Pause icon: two yellow vertical bars with dark outline.
            let yellow = rustudio_engine::theme::warn();
            let edge = Stroke::new(1.0, band());
            let c = btn.center();
            let left_bar = Rect::from_min_size(Pos2::new(c.x - 4.5, c.y - 5.0), Vec2::new(3.5, 10.0));
            let right_bar = Rect::from_min_size(Pos2::new(c.x + 1.0, c.y - 5.0), Vec2::new(3.5, 10.0));
            for bar in [left_bar, right_bar] {
                painter.rect_filled(bar, 0.5, yellow);
                painter.rect_stroke(bar, 0.5, edge, egui::StrokeKind::Outside);
            }
        } else {
            // Studio 0.748 Play icon: green right-pointing triangle.
            let green = if edit && len > 0.0 {
                rustudio_engine::theme::success()
            } else {
                Color32::from_rgb(65, 118, 78)
            };
            let c = btn.center();
            painter.add(egui::Shape::convex_polygon(
                vec![
                    Pos2::new(c.x - 4.0, c.y - 5.0),
                    Pos2::new(c.x + 5.0, c.y),
                    Pos2::new(c.x - 4.0, c.y + 5.0),
                ],
                green,
                Stroke::new(1.0, band()),
            ));
        }
        if edit && btn_resp.clicked() {
            self.game.edit_audio_preview_toggle(r);
        }

        if slider.width() > 16.0 {
            let frac = if len > 0.0 { (pos / len).clamp(0.0, 1.0) } else { 0.0 };
            crate::prop_slider::paint_slider(&painter, slider, frac);
            let sresp = p.ui.interact(
                slider,
                p.ui.id().with(("audio_preview_slider", r)),
                if edit && len > 0.0 { Sense::click_and_drag() } else { Sense::hover() },
            );
            if edit && len > 0.0 && (sresp.clicked() || sresp.dragged() || sresp.drag_started()) {
                if let Some(q) = sresp.interact_pointer_pos() {
                    let seek = crate::prop_slider::fraction_at(slider, q.x) * len;
                    self.game.edit_audio_preview_seek(r, seek);
                }
            }
        }
        if playing {
            p.ui.ctx().request_repaint();
        }
    }

    /// A ranged number (crate::prop_slider): the value as text, and, while
    /// the row is hovered or picked, Studio's spin box and slider. Dragging
    /// the slider updates the selection live and is one undo step.
    #[allow(clippy::too_many_arguments)]
    fn slider_cell(
        &mut self,
        p: &mut Painter,
        name: &str,
        value: &Variant,
        mixed: bool,
        spec: crate::prop_slider::SliderSpec,
        v: Rect,
        resp: &egui::Response,
        clicked_value: bool,
        edits: &mut Vec<Edit>,
    ) {
        use crate::prop_slider as ps;
        let cur = number_of(value).unwrap_or(0.0);
        let dragging = self.props.slider_drag.as_ref().is_some_and(|d| d.prop == name);
        if clicked_value {
            self.props.active_row = Some(name.to_string());
        }
        let editing = self.props.editing.as_ref().is_some_and(|(k, _)| k == name);
        // The pointer over the row (a press on the slider takes the row's
        // own hover away, so ask the pointer), a drag, typing, or picked.
        let over = p.ui.ctx().pointer_latest_pos().is_some_and(|q| resp.rect.contains(q));
        let held = p.ui.ctx().is_being_dragged(p.ui.id().with(("slider", name)));
        let shown = over || held || dragging || editing || self.props.active_row.as_deref() == Some(name);
        let text_val = if mixed { String::new() } else { fmt_num(cur) };
        if !shown {
            Self::value_label(p, v, &text_val, text());
            return;
        }
        // Studio's editor fills the value cell from the divider.
        let cell = Rect::from_min_max(Pos2::new(v.min.x - 4.0, v.min.y + 1.0), Pos2::new(v.max.x + 4.0, v.max.y));
        let spin = Rect::from_min_size(cell.min, Vec2::new(ps::SPIN_W.min(cell.width() * 0.5), cell.height()));
        let slider = Rect::from_min_max(Pos2::new(spin.max.x + 2.0, cell.min.y), cell.max);
        self.ui_rects.insert("props.slider", slider);
        self.ui_rects.insert("props.spin", spin);
        let painter = p.ui.painter().clone();
        let spin_bg = if is_dark_theme() { ps::SPIN_BG } else { rustudio_engine::theme::panel_alt() };
        painter.rect_filled(cell, 0.0, spin_bg);
        let arrows = Rect::from_min_max(Pos2::new(spin.max.x - 12.0, spin.min.y), spin.max);
        let up = Rect::from_min_max(arrows.min, Pos2::new(arrows.max.x, arrows.center().y));
        let down = Rect::from_min_max(Pos2::new(arrows.min.x, arrows.center().y), arrows.max);
        rustudio_engine::ti::paint(&painter, Rect::from_center_size(up.center() + Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-up", text());
        rustudio_engine::ti::paint(&painter, Rect::from_center_size(down.center() - Vec2::new(0.0, 1.5), Vec2::splat(9.0)), "chevron-down", text());
        let text_rect = Rect::from_min_max(spin.min + Vec2::new(4.0, 0.0), Pos2::new(arrows.min.x - 2.0, spin.max.y));
        let on_text = resp.interact_pointer_pos().is_some_and(|q| text_rect.contains(q));
        if let Some(t) = self.text_cell(p, name, text_rect, &text_val, false, clicked_value && on_text) {
            if let Some(nv) = parse_like(value, &t) {
                edits.push(Edit::Prop(name.to_string(), nv));
            }
        }
        // Arrows: one step (the slider's tick) up or down.
        for (rect, dir, key) in [(up, 1.0, "up"), (down, -1.0, "down")] {
            if p.ui.interact(rect, p.ui.id().with(("spin", name, key)), Sense::click()).clicked() {
                edits.push(Edit::Prop(name.to_string(), number_like(value, spec.nudge(cur, dir))));
                self.props.active_row = Some(name.to_string());
            }
        }
        ps::paint_slider(&painter, slider, spec.fraction(cur));
        let sresp = p.ui.interact(slider, p.ui.id().with(("slider", name)), Sense::click_and_drag());
        if sresp.drag_started() {
            let originals = self.game
                .doc
                .selection
                .iter()
                .filter_map(|&r| {
                    let c = self.game.doc.class_of(r)?;
                    if !has_prop(&c, name) {
                        return None;
                    }
                    self.prop_value(r, &c, name).map(|v| (r, v))
                })
                .collect();
            self.props.slider_drag = Some(SliderDrag { prop: name.to_string(), originals });
            self.props.active_row = Some(name.to_string());
        }
        if let Some(q) = sresp.interact_pointer_pos().filter(|_| sresp.dragged() || sresp.drag_started()) {
            let nv = spec.value_at(ps::fraction_at(slider, q.x));
            if (nv - cur).abs() > 1e-9 {
                let refs: Vec<Ref> = self.props.slider_drag.as_ref().map(|d| d.originals.iter().map(|(r, _)| *r).collect()).unwrap_or_default();
                for r in refs {
                    self.game.doc.set_prop_live(r, ustr(name), number_like(value, nv));
                }
            }
        }
        if sresp.drag_stopped() {
            if let Some(d) = self.props.slider_drag.take() {
                let changes: Vec<_> = d
                    .originals
                    .into_iter()
                    .filter_map(|(r, old)| {
                        let new = self.game.doc.prop(r, name)?;
                        (new != old).then(|| (r, ustr(name), Some(old), new))
                    })
                    .collect();
                if !changes.is_empty() {
                    self.game.doc.record_props(&format!("Set {name}"), changes);
                }
            }
        } else if sresp.clicked() {
            if let Some(q) = sresp.interact_pointer_pos() {
                edits.push(Edit::Prop(name.to_string(), number_like(value, spec.value_at(ps::fraction_at(slider, q.x)))));
            }
        }
    }

    /// Opens Studio's Select Color dialog for `prop` on the selection.
    pub fn open_color_dialog(&mut self, prop: &str, rgb: [u8; 3]) {
        let originals = self
            .game
            .doc
            .selection
            .iter()
            .filter_map(|&r| {
                let c = self.game.doc.class_of(r)?;
                if !has_prop(&c, prop) {
                    return None;
                }
                self.prop_value(r, &c, prop).map(|v| (r, v))
            })
            .collect();
        self.props.color_dialog = Some(crate::color_editors::ColorDialog::new(prop, originals, rgb, self.game.frame_no));
    }

    /// Opens the floating `NumberSequence` curve editor for `prop` across all
    /// selected instances that define that property.
    pub fn open_number_sequence_editor(&mut self, sel: &[Ref], prop: &str) {
        let targets: Vec<Ref> = sel
            .iter()
            .copied()
            .filter(|&r| self.game.doc.class_of(r).is_some_and(|c| has_prop(&c, prop)))
            .collect();
        let Some(&first) = targets.first() else {
            return;
        };
        let class_name = self.game.doc.class_of(first).map(|c| c.to_string()).unwrap_or_default();
        let instance_name = self
            .game
            .doc
            .dom
            .get_by_ref(first)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let fallback = NumberSequence {
            keypoints: vec![
                NumberSequenceKeypoint::new(0.0, 0.0, 0.0),
                NumberSequenceKeypoint::new(1.0, 0.0, 0.0),
            ],
        };
        let default_seq = match doc::class_default(&class_name, prop) {
            Some(Variant::NumberSequence(s)) => s,
            _ => fallback,
        };
        let current = match self.prop_value(first, &class_name, prop) {
            Some(Variant::NumberSequence(s)) => s,
            _ => default_seq.clone(),
        };
        self.props.number_seq_editor = Some(crate::number_sequence_editor::NumberSequenceEditor::new(
            targets,
            class_name,
            instance_name,
            prop.to_string(),
            &current,
            default_seq,
            self.game.doc.journal_end(),
            self.game.frame_no,
        ));
    }

    /// Draws the floating `NumberSequence` curve editor window when open,
    /// syncing external Undo/Redo changes and committing live/discrete edits.
    pub fn number_sequence_editor_ui(&mut self, ctx: &egui::Context) {
        use crate::number_sequence_editor::EditorAction;
        let Some(mut ed) = self.props.number_seq_editor.take() else {
            return;
        };
        ed.targets.retain(|r| self.game.doc.dom.get_by_ref(*r).is_some());
        let Some(&primary) = ed.targets.first() else {
            return;
        };
        if let Some(inst) = self.game.doc.dom.get_by_ref(primary) {
            if inst.class.as_str() != ed.class_name {
                ed.class_name = inst.class.to_string();
                ed.set_instance_name(inst.name.clone());
            } else if inst.name != ed.instance_name {
                ed.set_instance_name(inst.name.clone());
            }
        }
        let cur_journal = self.game.doc.journal_end();
        if cur_journal != ed.last_journal && !ed.is_dragging() {
            if let Some(Variant::NumberSequence(seq)) = self.prop_value(primary, &ed.class_name, &ed.prop) {
                ed.sync_from_external(&seq);
            }
            ed.last_journal = cur_journal;
        }

        let prop_ustr = ustr(&ed.prop);
        let targets_snapshot = ed.targets.clone();
        let doc_ref = &self.game.doc;
        let out = ed.ui(ctx, self.game.frame_no, || {
            targets_snapshot
                .iter()
                .filter_map(|&r| {
                    let inst = doc_ref.dom.get_by_ref(r)?;
                    Some((r, inst.properties.get(&prop_ustr).cloned()))
                })
                .collect()
        });

        match out.action {
            EditorAction::None => {}
            EditorAction::Live(seq) => {
                let val = Variant::NumberSequence(seq);
                for &r in &ed.targets {
                    self.game.doc.set_prop_live(r, prop_ustr, val.clone());
                }
                ed.last_journal = self.game.doc.journal_end();
            }
            EditorAction::CommitDrag { originals, sequence } => {
                let val = Variant::NumberSequence(sequence);
                let mut changes = Vec::with_capacity(originals.len());
                for (r, old) in originals {
                    if self.game.doc.dom.get_by_ref(r).is_some() {
                        self.game.doc.set_prop_live(r, prop_ustr, val.clone());
                        changes.push((r, prop_ustr, old, val.clone()));
                    }
                }
                if !changes.is_empty() {
                    self.game.doc.record_props(&format!("Set {}", ed.prop), changes);
                }
                ed.last_journal = self.game.doc.journal_end();
            }
            EditorAction::CommitDiscrete(seq) => {
                let val = Variant::NumberSequence(seq);
                let changes: Vec<_> = ed
                    .targets
                    .iter()
                    .copied()
                    .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
                    .map(|r| (r, prop_ustr, val.clone()))
                    .collect();
                if !changes.is_empty() {
                    self.game.doc.set_props(&format!("Set {}", ed.prop), changes, None);
                }
                ed.last_journal = self.game.doc.journal_end();
            }
        }

        if out.open {
            self.props.number_seq_editor = Some(ed);
        }
    }

    /// Opens the floating `ColorSequence` gradient editor for `prop` across all
    /// selected instances that define that property.
    pub fn open_color_sequence_editor(&mut self, sel: &[Ref], prop: &str) {
        let targets: Vec<Ref> = sel
            .iter()
            .copied()
            .filter(|&r| self.game.doc.class_of(r).is_some_and(|c| has_prop(&c, prop)))
            .collect();
        let Some(&first) = targets.first() else {
            return;
        };
        let class_name = self.game.doc.class_of(first).map(|c| c.to_string()).unwrap_or_default();
        let instance_name = self
            .game
            .doc
            .dom
            .get_by_ref(first)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let fallback = ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
            ],
        };
        let default_seq = match doc::class_default(&class_name, prop) {
            Some(Variant::ColorSequence(s)) => s,
            _ => fallback,
        };
        let current = match self.prop_value(first, &class_name, prop) {
            Some(Variant::ColorSequence(s)) => s,
            _ => default_seq,
        };
        self.props.color_seq_editor = Some(crate::color_sequence_editor::ColorSequenceEditor::new(
            targets,
            class_name,
            instance_name,
            prop.to_string(),
            &current,
            self.game.doc.journal_end(),
            self.game.frame_no,
        ));
    }

    /// Draws the floating `ColorSequence` gradient editor window when open,
    /// syncing external Undo/Redo changes and committing live/discrete edits.
    pub fn color_sequence_editor_ui(&mut self, ctx: &egui::Context) {
        use crate::color_sequence_editor::EditorAction;
        let Some(mut ed) = self.props.color_seq_editor.take() else {
            return;
        };
        ed.targets.retain(|r| self.game.doc.dom.get_by_ref(*r).is_some());
        let Some(&primary) = ed.targets.first() else {
            return;
        };
        if let Some(inst) = self.game.doc.dom.get_by_ref(primary) {
            if inst.class.as_str() != ed.class_name {
                ed.class_name = inst.class.to_string();
                ed.set_instance_name(inst.name.clone());
            } else if inst.name != ed.instance_name {
                ed.set_instance_name(inst.name.clone());
            }
        }
        let cur_journal = self.game.doc.journal_end();
        if cur_journal != ed.last_journal && !ed.is_dragging() {
            if let Some(Variant::ColorSequence(seq)) = self.prop_value(primary, &ed.class_name, &ed.prop) {
                ed.sync_from_external(&seq);
            }
            ed.last_journal = cur_journal;
        }

        let prop_ustr = ustr(&ed.prop);
        let targets_snapshot = ed.targets.clone();
        let doc_ref = &self.game.doc;
        let out = ed.ui(ctx, self.game.frame_no, || {
            targets_snapshot
                .iter()
                .filter_map(|&r| {
                    let inst = doc_ref.dom.get_by_ref(r)?;
                    Some((r, inst.properties.get(&prop_ustr).cloned()))
                })
                .collect()
        });

        match out.action {
            EditorAction::None => {}
            EditorAction::Live(seq) => {
                let val = Variant::ColorSequence(seq);
                for &r in &ed.targets {
                    self.game.doc.set_prop_live(r, prop_ustr, val.clone());
                }
                ed.last_journal = self.game.doc.journal_end();
            }
            EditorAction::CommitDrag { originals, sequence } => {
                let val = Variant::ColorSequence(sequence);
                let mut changes = Vec::with_capacity(originals.len());
                for (r, old) in originals {
                    if self.game.doc.dom.get_by_ref(r).is_some() {
                        self.game.doc.set_prop_live(r, prop_ustr, val.clone());
                        changes.push((r, prop_ustr, old, val.clone()));
                    }
                }
                if !changes.is_empty() {
                    self.game.doc.record_props(&format!("Set {}", ed.prop), changes);
                }
                ed.last_journal = self.game.doc.journal_end();
            }
            EditorAction::CommitDiscrete(seq) => {
                let val = Variant::ColorSequence(seq);
                let changes: Vec<_> = ed
                    .targets
                    .iter()
                    .copied()
                    .filter(|&r| self.game.doc.dom.get_by_ref(r).is_some())
                    .map(|r| (r, prop_ustr, val.clone()))
                    .collect();
                if !changes.is_empty() {
                    self.game.doc.set_props(&format!("Set {}", ed.prop), changes, None);
                }
                ed.last_journal = self.game.doc.journal_end();
            }
        }

        if out.open {
            self.props.color_seq_editor = Some(ed);
        }
    }

    /// Drives the floating "Select Color" dialog when opened from the Mobile
    /// Tool Settings bar while the Properties drawer is closed.
    pub(crate) fn mobile_color_dialog_ui(&mut self, ctx: &egui::Context) {
        if self.props.color_dialog.is_none() {
            return;
        }
        let mut edits = Vec::new();
        self.color_editors_ui(ctx, &mut edits);
    }

    /// The BrickColor popup and the Select Color dialog, when open.
    fn color_editors_ui(&mut self, ctx: &egui::Context, edits: &mut Vec<Edit>) {
        use crate::color_editors::{brick_popup_ui, color_dialog_ui, BrickPick, DialogOut};
        if let Some(mut pop) = self.props.brick_popup.take() {
            let first = self.game.doc.selection.first().copied();
            let current = first.and_then(|r| match self.game.doc.prop(r, &pop.prop) {
                Some(Variant::BrickColor(b)) => Some(b),
                _ => match self.game.doc.prop(r, "Color") {
                    Some(Variant::Color3uint8(c)) => Some(nearest_brick([c.r, c.g, c.b])),
                    _ => None,
                },
            });
            self.ui_rects.insert("brick.popup", Rect::from_min_size(crate::color_editors::popup_origin(ctx, &pop), crate::color_editors::POPUP_SIZE));
            match brick_popup_ui(ctx, &mut pop, current, self.game.frame_no) {
                BrickPick::None => self.props.brick_popup = Some(pop),
                BrickPick::Close => {}
                BrickPick::Picked(b) => edits.push(Edit::Prop(pop.prop.clone(), Variant::BrickColor(b))),
                BrickPick::MoreColors => {
                    // Studio's More Colors opens the colour dialog on Color.
                    let rgb = current.map(rustudio_render::scene::brick_rgb).unwrap_or([163, 162, 165]);
                    let prop = if first.and_then(|r| self.game.doc.class_of(r)).is_some_and(|c| doc::is_a(&c, "BasePart")) { "Color" } else { pop.prop.as_str() };
                    let prop = prop.to_string();
                    self.open_color_dialog(&prop, rgb);
                }
            }
        }
        if let Some(mut d) = self.props.color_dialog.take() {
            let mut custom = self.props.custom_colors;
            let out = color_dialog_ui(ctx, &mut d, &mut custom, self.game.frame_no);
            self.ui_rects.insert("color.dialog", Rect::from_min_size(d.origin(ctx), crate::color_editors::DIALOG_SIZE));
            self.props.custom_colors = custom;
            match out {
                DialogOut::None => self.props.color_dialog = Some(d),
                DialogOut::Changed(c) => {
                    // Live, as Studio: the part changes while the dialog is open.
                    for (r, old) in &d.originals {
                        self.game.doc.set_prop_live(*r, ustr(&d.prop), color_variant(old, c));
                    }
                    self.props.color_dialog = Some(d);
                }
                DialogOut::Ok => {
                    // Every live change of the dialog becomes one undo step.
                    let changes: Vec<_> = d
                        .originals
                        .iter()
                        .map(|(r, old)| (*r, ustr(&d.prop), Some(old.clone()), color_variant(old, d.rgb)))
                        .collect();
                    for (r, n, _, v) in &changes {
                        self.game.doc.set_prop_live(*r, *n, v.clone());
                    }
                    self.game.doc.record_props(&format!("Set {}", d.prop), changes);
                }
                DialogOut::Cancel => {
                    for (r, old) in &d.originals {
                        self.game.doc.set_prop_live(*r, ustr(&d.prop), old.clone());
                    }
                }
            }
        }
    }

    /// A CFrame row with Position and Orientation under it (Studio's Transform / Pivot rows).
    fn frame_rows(&mut self, p: &mut Painter, sel: &[Ref], first: Ref, label: &str, f: Frame, edits: &mut Vec<Edit>) {
        let xf = self.frame_value(first, f).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
        let (r, _, resp) = Self::cells(p, label);
        self.props.row_rects.insert(label.to_string(), r);
        let folded = self.props.open_rows.contains(&format!("fold:{label}"));
        Self::name_text(p, r, 0.0, label, text(), Some(!folded));
        self.props.drawn.push(label.to_string());
        if resp.clicked() {
            let k = format!("fold:{label}");
            if !self.props.open_rows.remove(&k) {
                self.props.open_rows.insert(k);
            }
        }
        if folded {
            return;
        }
        let other_xfs: Vec<Xform> = sel
            .iter()
            .skip(1)
            .filter_map(|&r| self.frame_value(r, f))
            .collect();
        for (is_pos, part, value) in [(true, "Position", xf.pos), (false, "Orientation", xf.orientation_deg())] {
            let key = format!("{label}.{part}");
            let (r, v, resp) = Self::cells(p, &key);
            self.props.row_rects.insert(key.clone(), r);
            let open = self.props.open_rows.contains(&key);
            Self::name_text(p, r, 1.0, part, text(), Some(open));
            let on_value = resp.interact_pointer_pos().is_some_and(|q| q.x >= v.min.x);
            if resp.clicked() && !on_value {
                if !self.props.open_rows.remove(&key) {
                    self.props.open_rows.insert(key.clone());
                }
            }
            let mixed = other_xfs.iter().any(|ox| {
                let ov = if is_pos { ox.pos } else { ox.orientation_deg() };
                (ov - value).abs().max_element() > 1e-4
            });
            let shown = if mixed { String::new() } else { fmt_v3(value) };
            if let Some(t) = self.text_cell(p, &key, v, &shown, false, resp.clicked() && on_value) {
                if let Some(n) = parse_v3(&t) {
                    let (pos, ori) = if is_pos { (Some(n), None) } else { (None, Some(n)) };
                    edits.push(Edit::Frame(f, pos, ori));
                }
            }
            if open {
                for (i, axis) in ["X", "Y", "Z"].iter().enumerate() {
                    let akey = format!("{key}.{axis}");
                    let (ar, av, aresp) = Self::cells(p, &akey);
                    self.props.row_rects.insert(akey.clone(), ar);
                    Self::name_text(p, ar, 2.0, axis, text(), None);
                    let comp_mixed = other_xfs.iter().any(|ox| {
                        let ov = if is_pos { ox.pos } else { ox.orientation_deg() };
                        (ov[i] - value[i]).abs() > 1e-4
                    });
                    let comp_shown = if comp_mixed { String::new() } else { fmt_num(value[i] as f64) };
                    let on_sub_val = aresp.interact_pointer_pos().is_some_and(|q| q.x >= av.min.x);
                    if let Some(t) = self.text_cell(p, &akey, av, &comp_shown, false, aresp.clicked() && on_sub_val) {
                        if let Ok(x) = t.trim().parse::<f32>() {
                            if x.is_finite() {
                                edits.push(Edit::FrameAxis(f, is_pos, i, x));
                            }
                        }
                    }
                }
            }
        }
    }

    fn frame_value(&self, r: Ref, f: Frame) -> Option<Xform> {
        let offset = cf_of(self.game.doc.prop(r, "PivotOffset")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
        match f {
            Frame::PartCFrame => cf_of(self.game.doc.prop(r, "CFrame")),
            Frame::CameraCFrame | Frame::CameraFocus => {
                let name = if f == Frame::CameraFocus { "Focus" } else { "CFrame" };
                let mut xf = cf_of(self.game.doc.prop(r, name)).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                if self.edit_camera() == Some(r) {
                    let cam = &self.game.cam;
                    if f == Frame::CameraFocus {
                        xf.pos = cam.focus;
                    } else {
                        xf.pos = cam.pos;
                        xf.rot = Mat3::from_cols(cam.right(), cam.up(), -cam.forward());
                    }
                }
                Some(xf)
            }
            Frame::PartOrigin => cf_of(self.game.doc.prop(r, "CFrame")).map(|c| mul(&c, &offset)),
            Frame::PivotOffset => Some(offset),
            Frame::ModelOrigin | Frame::WorldPivot => crate::part_drag::editor_model_pivot(&self.game.doc, r),
            // An Attachment's CFrame defaults to identity, as Roblox's does.
            Frame::AttachmentCFrame => Some(cf_of(self.game.doc.prop(r, "CFrame")).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY })),
            Frame::AttachmentWorldCFrame => rustudio_core::attachment::world(&self.game.doc, r, false),
        }
    }

    fn tags_section(&mut self, p: &mut Painter, first: Ref, edits: &mut Vec<Edit>) {
        let mut plus = false;
        self.band(p, "Tags", false, Some(&mut plus));
        let tags: Vec<String> = match self.game.doc.prop(first, "Tags") {
            Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
            _ => Vec::new(),
        };
        if plus {
            self.props.editing = Some(("tag:new".into(), String::new()));
            self.props.edit_initial = Some(String::new());
            self.props.edit_open_frame = self.game.frame_no;
            let eid = egui::Id::new(("prop_edit", "tag:new"));
            p.ui.ctx().memory_mut(|m| m.request_focus(eid));
            ensure_ime_output(p.ui.ctx(), p.ui.max_rect(), p.ui.clip_rect());
            crate::android_bridge::show_keyboard_now();
        }
        if self.props.editing.as_ref().is_some_and(|(k, _)| k == "tag:new") {
            let (_, v, _) = Self::cells(p, "tag:new");
            if let Some(t) = self.text_cell(p, "tag:new", v, "", false, false) {
                if !t.trim().is_empty() {
                    edits.push(Edit::AddTag(t.trim().to_string()));
                }
            }
        }
        if tags.is_empty() {
            let (r, _, _) = Self::cells(p, "tags:none");
            let empty_col = if is_dark_theme() { read_only().gamma_multiply(1.6) } else { read_only() };
            Self::name_text(p, r, -0.5, "No Tags have been added yet", empty_col, None);
        }
        for t in tags {
            let (r, v, resp) = Self::cells(p, &format!("tag:{t}"));
            Self::name_text(p, r, 0.0, &t, text(), None);
            let x = Rect::from_center_size(Pos2::new(v.max.x - 8.0, v.center().y), Vec2::splat(12.0));
            rustudio_engine::ti::paint(p.ui.painter(), x, "x", text());
            if resp.clicked() && resp.interact_pointer_pos().is_some_and(|q| x.expand(3.0).contains(q)) {
                edits.push(Edit::RemoveTag(t));
            }
        }
    }

    fn attributes_section(&mut self, p: &mut Painter, first: Ref) {
        let mut plus = false;
        self.band(p, "Attributes", false, Some(&mut plus));
        let attrs: Vec<(String, String)> = match self.game.doc.prop(first, "Attributes") {
            Some(Variant::Attributes(a)) => {
                let mut v: Vec<(String, String)> = a
                    .iter()
                    .filter(|(k, _)| !k.starts_with("RBX_"))
                    .map(|(k, v)| (k.clone(), value_text(&self.game.doc, v)))
                    .collect();
                v.sort();
                v
            }
            _ => Vec::new(),
        };
        if attrs.is_empty() {
            let (r, _, _) = Self::cells(p, "attrs:none");
            let empty_col = if is_dark_theme() { read_only().gamma_multiply(1.6) } else { read_only() };
            Self::name_text(p, r, -0.5, "No Attribute has been added yet", empty_col, None);
        }
        for (k, v) in attrs {
            let (r, vr, _) = Self::cells(p, &format!("attr:{k}"));
            Self::name_text(p, r, 0.0, &k, text(), None);
            Self::value_label(p, vr, &v, text());
        }
    }

    /// Whether `candidate` can be assigned to `prop` on `targets` expecting `expected_class`.
    pub fn ref_value_accepts(&self, prop: &str, targets: &[Ref], expected_class: &str, candidate: Ref) -> bool {
        ref_value_accepts_in_doc(&self.game.doc, prop, targets, expected_class, candidate)
    }

    /// Whether `candidate` can be assigned to the currently active `Variant::Ref` picker.
    pub fn ref_pick_accepts(&self, candidate: Ref) -> bool {
        let Some(pick) = self.props.ref_pick.as_ref() else {
            return false;
        };
        self.ref_value_accepts(&pick.prop, &pick.targets, &pick.expected_class, candidate)
    }

    /// Completes the active `Variant::Ref` picker with `picked`, keeping selection intact.
    pub fn commit_ref_pick(&mut self, picked: Ref) -> bool {
        if !self.ref_pick_accepts(picked) {
            return false;
        }
        let Some(pick) = self.props.ref_pick.take() else {
            return false;
        };
        if pick.prop == "Parent" {
            let n = self.game.doc.reparent(&pick.targets, picked);
            if n > 0 {
                self.explorer.expanded.insert(picked);
            }
            return n > 0;
        }
        let mut changes = Vec::new();
        for &r in &pick.targets {
            let Some(c) = self.game.doc.class_of(r) else { continue };
            if !has_prop(&c, &pick.prop) {
                continue;
            }
            if c.as_str() == "WeldConstraint" && matches!(pick.prop.as_str(), "Part0" | "Part1") {
                changes.extend(weld_constraint_part_changes(&self.game.doc, r, &pick.prop, picked));
            } else {
                changes.push((r, ustr(&pick.prop), Variant::Ref(picked)));
            }
        }
        if !changes.is_empty() {
            self.game.doc.set_props(&format!("Set {}", pick.prop), changes, None);
            true
        } else {
            false
        }
    }

    fn edit_camera(&self) -> Option<Ref> {
        if self.game.play.is_some() {
            return None;
        }
        let doc = &self.game.doc;
        match doc.prop(doc.workspace()?, "CurrentCamera") {
            Some(Variant::Ref(r)) if doc.exists(r) => Some(r),
            _ => None,
        }
    }

    // Properties and undo/redo must move the viewport even without a plugin
    // tick. Only follow fields actually changed on the active edit camera.
    pub(crate) fn follow_camera_edits(&mut self, since: u64) {
        let Some(camera) = self.edit_camera() else { return };
        let doc = &self.game.doc;
        let Some(marks) = doc.marks_since(since) else { return };
        let cam = &mut self.game.cam;
        for mark in marks {
            let doc::Mark::Prop(r, name) = mark else { continue };
            if *r != camera { continue }
            match name.as_str() {
                "CFrame" => {
                    if let Some(xf) = cf_of(doc.prop(camera, "CFrame")) {
                        cam.view_transition = None;
                        cam.pos = xf.pos;
                        cam.set_rotation(xf.rot);
                    }
                }
                "Focus" => {
                    if let Some(xf) = cf_of(doc.prop(camera, "Focus")) {
                        cam.view_transition = None;
                        cam.focus = xf.pos;
                    }
                }
                "FieldOfView" => {
                    if let Some(fov) = doc::f32_of(doc.prop(camera, "FieldOfView")) {
                        cam.fov_deg = fov.clamp(1.0, 120.0);
                    }
                }
                _ => {}
            }
        }
    }

    fn apply_prop_edits(&mut self, sel: &[Ref], first: Ref, edits: Vec<Edit>) {
        if edits.is_empty() { return }
        // Record the actual pre-edit view for undo, including an unsaved camera.
        if self.game.doc.class_of(first).is_some_and(|c| c == "Camera")
            && self.edit_camera().is_some_and(|c| sel.contains(&c))
        {
            self.game.sync_camera_to_doc();
        }
        for e in edits {
            let since = self.game.doc.journal_end();
            match e {
                Edit::Prop(name, Variant::Ref(target)) if name == "Parent" => {
                    if target.is_some()
                        && !sel.iter().any(|&t| t == target || self.game.doc.is_ancestor(t, target))
                    {
                        if self.game.doc.reparent(sel, target) > 0 {
                            self.explorer.expanded.insert(target);
                        }
                    }
                }
                Edit::Prop(name, v) if name == "Name" => {
                    if let Variant::String(n) = v {
                        let n = n.trim().to_string();
                        if !n.is_empty() {
                            for r in sel {
                                self.game.doc.rename(*r, &n);
                            }
                        }
                    }
                }
                // A part's BrickColor sets its Color (the colour it is drawn with).
                Edit::Prop(name, Variant::BrickColor(b)) if name == "BrickColor" && self.game.doc.class_of(first).is_some_and(|c| doc::is_a(&c, "BasePart")) => {
                    let rgb = rustudio_render::scene::brick_rgb(b);
                    let changes = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart")))
                        .map(|r| (r, ustr("Color"), Variant::Color3uint8(Color3uint8::new(rgb[0], rgb[1], rgb[2]))))
                        .collect();
                    self.game.doc.set_props("Set BrickColor", changes, None);
                }
                // A script's Enabled box sets Enabled and clears an old Disabled.
                Edit::Prop(name, Variant::Bool(on)) if name == "Enabled" && self.game.doc.class_of(first).is_some_and(|c| doc::is_a(&c, "BaseScript")) => {
                    let changes = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BaseScript")))
                        .flat_map(|r| [(r, ustr("Enabled"), Variant::Bool(on)), (r, ustr("Disabled"), Variant::Bool(!on))])
                        .collect();
                    self.game.doc.set_props("Set Enabled", changes, None);
                }
                // A WeldConstraint's Enabled box keeps `State` bit 0 in sync so
                // saving and Team Create replication persist the enabled flag.
                Edit::Prop(name, Variant::Bool(on)) if name == "Enabled" && self.game.doc.class_of(first).as_deref() == Some("WeldConstraint") => {
                    let changes = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).as_deref() == Some("WeldConstraint"))
                        .flat_map(|r| {
                            let prev = match self.game.doc.prop(r, "State") {
                                Some(Variant::Int32(s)) => s,
                                _ => 3,
                            };
                            let next = if on { prev | 1 } else { prev & !1 };
                            [(r, ustr("Enabled"), Variant::Bool(on)), (r, ustr("State"), Variant::Int32(next))]
                        })
                        .collect();
                    self.game.doc.set_props("Set Enabled", changes, None);
                }
                // Writing WeldConstraint.Part0 / Part1 (drag-and-drop or × clear)
                // keeps Part0Internal / Part1Internal, CFrame0, and State bit 2 in sync.
                Edit::Prop(name, Variant::Ref(target))
                    if matches!(name.as_str(), "Part0" | "Part1")
                        && self.game.doc.class_of(first).as_deref() == Some("WeldConstraint") =>
                {
                    let mut changes = Vec::new();
                    for &r in sel {
                        if self.game.doc.class_of(r).as_deref() == Some("WeldConstraint") {
                            changes.extend(weld_constraint_part_changes(&self.game.doc, r, &name, target));
                        }
                    }
                    if !changes.is_empty() {
                        self.game.doc.set_props(&format!("Set {name}"), changes, None);
                    }
                }
                // Changing CollisionFidelity on a MeshPart also recomputes its
                // stored CSGPHS v8 PhysicalConfigData + Unscaled* mass/inertia
                // properties when mesh bytes are locally available (or Box).
                Edit::Prop(name, Variant::Enum(e)) if name == "CollisionFidelity" => {
                    let changes = collision_fidelity_prop_changes(&self.game.doc, sel, e);
                    self.game.doc.set_props("Set CollisionFidelity", changes, None);
                }
                // Ticking CustomPhysicalProperties seeds each part from its
                // material's physical properties (or resets to Default).
                Edit::Prop(name, Variant::Bool(on)) if name == "CustomPhysicalProperties" => {
                    let changes: Vec<_> = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart")))
                        .map(|r| {
                            let v = Variant::PhysicalProperties(if on {
                                let a = part_phys_array(&self.game.doc, r);
                                PhysicalProperties::Custom(CustomPhysicalProperties::new(
                                    a[0], a[1], a[2], a[3], a[4], a[5],
                                ))
                            } else {
                                PhysicalProperties::Default
                            });
                            (r, ustr("CustomPhysicalProperties"), v)
                        })
                        .collect();
                    self.game.doc.set_props("Set CustomPhysicalProperties", changes, None);
                }
                Edit::CustomPhysField(idx, val) => {
                    let changes: Vec<_> = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart")))
                        .map(|r| {
                            let mut a = part_phys_array(&self.game.doc, r);
                            a[idx] = val;
                            let v = Variant::PhysicalProperties(PhysicalProperties::Custom(
                                CustomPhysicalProperties::new(a[0], a[1], a[2], a[3], a[4], a[5]),
                            ));
                            (r, ustr("CustomPhysicalProperties"), v)
                        })
                        .collect();
                    if !changes.is_empty() {
                        self.game.doc.set_props("Set CustomPhysicalProperties", changes, None);
                    }
                }
                // Editing AudioContent on Sound / AudioPlayer keeps legacy
                // SoundId / Asset in sync (Roblox treats the pair as one property).
                Edit::Prop(name, Variant::Content(c))
                    if name == "AudioContent"
                        && self.game.doc.class_of(first).is_some_and(|cl| matches!(cl.as_str(), "Sound" | "AudioPlayer")) =>
                {
                    let uri = c.as_uri().unwrap_or("").to_string();
                    let mut changes = Vec::new();
                    for &r in sel {
                        match self.game.doc.class_of(r).as_deref() {
                            Some("Sound") => {
                                changes.push((r, ustr("AudioContent"), Variant::Content(c.clone())));
                                changes.push((r, ustr("SoundId"), Variant::ContentId(uri.clone().into())));
                            }
                            Some("AudioPlayer") => {
                                changes.push((r, ustr("AudioContent"), Variant::Content(c.clone())));
                                changes.push((r, ustr("Asset"), Variant::ContentId(uri.clone().into())));
                            }
                            _ => {}
                        }
                    }
                    self.game.doc.set_props("Set AudioContent", changes, None);
                }
                // Editing Image / ImageContent on ImageLabel / ImageButton keeps the twin in sync.
                Edit::Prop(name, v)
                    if matches!(name.as_str(), "Image" | "ImageContent")
                        && self.game.doc.class_of(first).is_some_and(|cl| matches!(cl.as_str(), "ImageLabel" | "ImageButton")) =>
                {
                    let uri = match &v {
                        Variant::Content(c) => c.as_uri().unwrap_or("").to_string(),
                        Variant::ContentId(c) => c.as_str().to_string(),
                        _ => String::new(),
                    };
                    let mut changes = Vec::new();
                    for &r in sel {
                        if self.game.doc.class_of(r).is_some_and(|cl| matches!(cl.as_str(), "ImageLabel" | "ImageButton")) {
                            changes.push((r, ustr("Image"), Variant::ContentId(uri.clone().into())));
                            changes.push((r, ustr("ImageContent"), Variant::Content(rbx_dom_weak::types::Content::from(uri.clone()))));
                        }
                    }
                    self.game.doc.set_props(&format!("Set {name}"), changes, None);
                }
                // An Attachment's axes are not stored: setting one turns the
                // attachment's CFrame (attachment_axis_change).
                Edit::Prop(name, Variant::Vector3(v))
                    if matches!(name.as_str(), "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis")
                        && self.game.doc.class_of(first).is_some_and(|c| doc::is_a(&c, "Attachment")) =>
                {
                    let v = rustudio_core::math::v3(v);
                    let changes: Vec<_> = sel
                        .iter()
                        .filter_map(|&r| self.attachment_axis_change(r, &name, v))
                        .collect();
                    if !changes.is_empty() {
                        self.game.doc.set_props(&format!("Set {name}"), changes, None);
                    }
                }
                Edit::Prop(name, Variant::Bool(on))
                    if name == "Use2022Materials"
                        && self.game.doc.class_of(first).as_deref() == Some("MaterialService") =>
                {
                    let mut changes = Vec::new();
                    for &r in sel {
                        if self.game.doc.class_of(r).as_deref() == Some("MaterialService") {
                            changes.push((r, ustr("Use2022Materials"), Variant::Bool(on)));
                            changes.push((r, ustr("Use2022MaterialsXml"), Variant::Bool(on)));
                        }
                    }
                    if !changes.is_empty() {
                        self.game.doc.set_props("Set Use2022Materials", changes, None);
                    }
                }
                Edit::Prop(name, v) => {
                    let targets: Vec<Ref> = sel
                        .iter()
                        .copied()
                        .filter(|r| self.game.doc.class_of(*r).is_some_and(|c| has_prop(&c, &name)))
                        .collect();
                    let changes = targets
                        .iter()
                        .map(|r| {
                            let val = match (&v, self.game.doc.class_of(*r)) {
                                // Same bounds as the Camera.FieldOfView Luau setter.
                                (Variant::Float32(f), Some(c)) if c == "Camera" && name == "FieldOfView" => {
                                    Variant::Float32(f.clamp(1.0, 120.0))
                                }
                                (Variant::Float32(f), Some(c)) => rustudio_core::mech::setter_clamp(&c, &name, *f)
                                    .map(Variant::Float32)
                                    .unwrap_or_else(|| v.clone()),
                                (Variant::Vector3(vec), Some(c)) if name == "Size" && doc::is_a(&c, "BasePart") => {
                                    let m = rustudio_core::mech::MIN_PART_SIZE;
                                    Variant::Vector3(rbx_dom_weak::types::Vector3::new(
                                        vec.x.max(m),
                                        vec.y.max(m),
                                        vec.z.max(m),
                                    ))
                                }
                                _ => v.clone(),
                            };
                            (*r, ustr(&name), val)
                        })
                        .collect();
                    self.game.doc.set_props(&format!("Set {name}"), changes, Some(format!("prop:{name}:{targets:?}")));
                }
                Edit::SubProp(name, sub) => {
                    // A per-component edit (X / Y / Z under the row) of an
                    // Attachment axis turns the CFrame too, not a stored prop.
                    let attachment_axis = matches!(name.as_str(), "Axis" | "SecondaryAxis" | "WorldAxis" | "WorldSecondaryAxis")
                        && self.game.doc.class_of(first).is_some_and(|c| doc::is_a(&c, "Attachment"));
                    if attachment_axis {
                        let changes: Vec<_> = sel
                            .iter()
                            .filter_map(|&r| {
                                let c = self.game.doc.class_of(r)?;
                                if !doc::is_a(&c, "Attachment") {
                                    return None;
                                }
                                let Variant::Vector3(nv) = self.prop_value(r, &c, &name).and_then(|old| sub.apply(&old))? else {
                                    return None;
                                };
                                self.attachment_axis_change(r, &name, rustudio_core::math::v3(nv))
                            })
                            .collect();
                        if !changes.is_empty() {
                            self.game.doc.set_props(&format!("Set {name}"), changes, None);
                        }
                        continue;
                    }
                    let mut changes = Vec::new();
                    for &r in sel {
                        let Some(c) = self.game.doc.class_of(r).map(|s| s.to_string()) else { continue };
                        if !has_prop(&c, &name) {
                            continue;
                        }
                        if let Some(old) = self.prop_value(r, &c, &name) {
                            if let Some(mut nv) = sub.apply(&old) {
                                if name == "Size" && doc::is_a(&c, "BasePart") {
                                    if let Variant::Vector3(vec) = &mut nv {
                                        let m = rustudio_core::mech::MIN_PART_SIZE;
                                        vec.x = vec.x.max(m);
                                        vec.y = vec.y.max(m);
                                        vec.z = vec.z.max(m);
                                    }
                                }
                                changes.push((r, ustr(&name), nv));
                            }
                        }
                    }
                    if !changes.is_empty() {
                        self.game.doc.set_props(&format!("Set {name}"), changes, None);
                    }
                }
                Edit::Frame(f, pos, ori) => self.set_frame_multi(sel, f, pos, ori),
                Edit::FrameAxis(f, is_pos, axis, val) => self.set_frame_axis_multi(sel, f, is_pos, axis, val),
                Edit::AddTag(t) => self.edit_tags(sel, |tags| {
                    if !tags.contains(&t) {
                        tags.push(t.clone());
                    }
                }),
                Edit::RemoveTag(t) => self.edit_tags(sel, |tags| tags.retain(|x| *x != t)),
            }
            self.follow_camera_edits(since);
        }
    }

    fn edit_tags(&mut self, sel: &[Ref], f: impl Fn(&mut Vec<String>)) {
        let changes = sel
            .iter()
            .map(|r| {
                let mut tags: Vec<String> = match self.game.doc.prop(*r, "Tags") {
                    Some(Variant::Tags(t)) => t.iter().map(|s| s.to_string()).collect(),
                    _ => Vec::new(),
                };
                f(&mut tags);
                (*r, ustr("Tags"), Variant::Tags(Tags::from(tags)))
            })
            .collect();
        self.game.doc.set_props("Set Tags", changes, None);
    }

    /// Collects DOM changes for one Transform / Pivot edit on `r`.
    /// Preserves `cur.rot` verbatim when `ori` is `None` (no Euler round-trip
    /// drift when editing Position alone).
    fn frame_changes_for(&self, r: Ref, f: Frame, pos: Option<Vec3>, ori: Option<Vec3>) -> Vec<(Ref, rbx_dom_weak::Ustr, Variant)> {
        let Some(cur) = self.frame_value(r, f) else {
            return Vec::new();
        };
        let new = match ori {
            Some(deg) => {
                let mut xf = Xform::from_orientation_deg(pos.unwrap_or(cur.pos), deg);
                xf.rot = Xform::round_rotation_if_exact(xf.rot);
                xf
            }
            None => Xform { pos: pos.unwrap_or(cur.pos), rot: cur.rot },
        };
        let cf = |x: &Xform| Variant::CFrame(x.to_cframe());
        match f {
            Frame::PartCFrame | Frame::AttachmentCFrame | Frame::CameraCFrame => vec![(r, ustr("CFrame"), cf(&new))],
            Frame::CameraFocus => vec![(r, ustr("Focus"), cf(&new))],
            Frame::PivotOffset => vec![(r, ustr("PivotOffset"), cf(&new))],
            Frame::PartOrigin => {
                let offset = cf_of(self.game.doc.prop(r, "PivotOffset")).unwrap_or(Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY });
                let part = mul(&new, &offset.inverse());
                vec![(r, ustr("CFrame"), cf(&part))]
            }
            Frame::WorldPivot => vec![(r, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(new.to_cframe())))],
            Frame::ModelOrigin => {
                // Move every BasePart descendant (including Models outside Workspace)
                // relative to `cur.pos` -> `new.pos` without world-origin cancellation.
                let rot = Xform::round_rotation_if_exact(new.rot * cur.rot.transpose());
                let mut changes: Vec<(Ref, rbx_dom_weak::Ustr, Variant)> = self.game
                    .doc
                    .dom
                    .descendants_of(r)
                    .filter(|i| doc::is_a(&i.class, "BasePart"))
                    .map(|i| i.referent())
                    .filter_map(|p| {
                        cf_of(self.game.doc.prop(p, "CFrame")).map(|c| {
                            let mut moved = c.apply_about(cur.pos, new.pos, rot).orthonormalized();
                            moved.rot = Xform::round_rotation_if_exact(moved.rot);
                            (p, ustr("CFrame"), cf(&moved))
                        })
                    })
                    .collect();
                changes.push((r, ustr("WorldPivotData"), Variant::OptionalCFrame(Some(new.to_cframe()))));
                changes
            }
            Frame::AttachmentWorldCFrame => {
                // WorldCFrame is the parent part's frame (with the Bones above
                // it) × the stored local CFrame; write the local part without
                // world-origin cancellation.
                let parent = rustudio_core::attachment::parent(&self.game.doc, r, true)
                    .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
                let local = parent.to_local(&new);
                vec![(r, ustr("CFrame"), cf(&local))]
            }
        }
    }

    fn frame_undo_label(f: Frame) -> &'static str {
        match f {
            Frame::PartCFrame | Frame::AttachmentCFrame | Frame::CameraCFrame => "Set CFrame",
            Frame::CameraFocus => "Set Focus",
            Frame::PivotOffset => "Set PivotOffset",
            Frame::PartOrigin | Frame::ModelOrigin => "Set Origin",
            Frame::WorldPivot => "Set WorldPivot",
            Frame::AttachmentWorldCFrame => "Set WorldCFrame",
        }
    }

    fn set_frame_multi(&mut self, sel: &[Ref], f: Frame, pos: Option<Vec3>, ori: Option<Vec3>) {
        let mut changes = Vec::new();
        for &r in sel {
            changes.extend(self.frame_changes_for(r, f, pos, ori));
        }
        if !changes.is_empty() {
            self.game.doc.set_props(Self::frame_undo_label(f), changes, None);
        }
    }

    fn set_frame_axis_multi(&mut self, sel: &[Ref], f: Frame, is_pos: bool, axis: usize, val: f32) {
        let mut changes = Vec::new();
        for &r in sel {
            let Some(cur) = self.frame_value(r, f) else { continue };
            let (pos, ori) = if is_pos {
                let mut v = cur.pos;
                v[axis] = val;
                (Some(v), None)
            } else {
                let mut v = cur.orientation_deg();
                v[axis] = val;
                (None, Some(v))
            };
            changes.extend(self.frame_changes_for(r, f, pos, ori));
        }
        if !changes.is_empty() {
            self.game.doc.set_props(Self::frame_undo_label(f), changes, None);
        }
    }

    /// The `CFrame` change that sets `Attachment.Axis` / `SecondaryAxis` (or
    /// their World versions), the same rule as the Lua runtime's setter
    /// (crates/rustudio-engine/src/runtime.rs): Axis becomes the X axis and
    /// the old Y is made perpendicular to it (Z = X × Y); SecondaryAxis
    /// keeps X and takes Y perpendicular to it. A zero vector changes
    /// nothing.
    fn attachment_axis_change(&self, r: Ref, name: &str, v: Vec3) -> Option<(Ref, rbx_dom_weak::Ustr, Variant)> {
        let doc = &self.game.doc;
        if !doc.class_of(r).is_some_and(|c| doc::is_a(&c, "Attachment")) {
            return None;
        }
        let local_cf = cf_of(doc.prop(r, "CFrame")).unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        let parent = rustudio_core::attachment::parent(doc, r, true)
            .unwrap_or(Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY });
        let v = if name.starts_with("World") { parent.rot.transpose() * v } else { v };
        let rot = attachment_rot_after_axis(local_cf.rot, v, name.ends_with("SecondaryAxis"));
        Some((r, ustr("CFrame"), Variant::CFrame(Xform { pos: local_cf.pos, rot }.to_cframe())))
    }
}

#[allow(clippy::too_many_arguments)]
fn text_cell_on(
    props: &mut PropertiesState,
    frame_no: u64,
    p: &mut Painter,
    key: &str,
    v: Rect,
    shown: &str,
    ro: bool,
    clicked: bool,
) -> Option<String> {
    use egui::text::{CCursor, CCursorRange};
    let eid = egui::Id::new(("prop_edit", key));
    let ctx = p.ui.ctx().clone();
    let (pressed, down, pos, now, shift) =
        p.ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos(), i.time, i.modifiers.shift));
    // Count quick presses once a frame (1 = caret, 2 = word, 3 = all).
    if pressed && props.press_frame != frame_no {
        props.press_frame = frame_no;
        let near = pos.zip(props.press_pos).is_some_and(|(a, b)| a.distance(b) < 6.0);
        props.press_count = if near && now - props.press_time < 0.4 { props.press_count % 3 + 1 } else { 1 };
        props.press_time = now;
        props.press_pos = pos;
    }
    let editing = props.editing.as_ref().is_some_and(|(k, _)| k == key);
    if !editing {
        Editor::value_label(p, v, shown, if ro { read_only() } else { text() });
        if clicked && !ro {
            props.editing = Some((key.to_string(), shown.to_string()));
            props.edit_initial = Some(shown.to_string());
            props.select_all_pending = true;
            props.edit_open_frame = frame_no;
            // The opening click selects all; do not count it toward double/triple
            // click so the next click inside the box always places the caret.
            props.press_count = 0;
            props.press_pos = None;
            let mut st = egui::text_edit::TextEditState::default();
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(shown.chars().count()))));
            st.store(&ctx, eid);
            // Request focus immediately so on the next frame `has_focus(eid)`
            // (and `owns_ime_events(eid)`) is already true — egui 0.36
            // collapses any non-empty cursor selection when `!owns_ime_events`.
            ctx.memory_mut(|m| m.request_focus(eid));
            ensure_ime_output(&ctx, v, p.ui.clip_rect());
            if rustudio_core::rustudio_settings::mobile_ui() && v.is_positive() {
                p.ui.scroll_to_rect(v.expand2(Vec2::new(0.0, 28.0)), Some(egui::Align::Center));
            }
            crate::android_bridge::show_keyboard_now();
            props.drag = None;
            props.edit_layout = None;
            ctx.request_repaint();
        }
        return None;
    }
    let mut text = props.editing.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
    let mobile = rustudio_core::rustudio_settings::mobile_ui();
    let cell_hit = |q: Pos2| {
        v.contains(q)
            || props
                .edit_layout
                .as_ref()
                .is_some_and(|l| l.0 == key && l.3.contains(q))
    };
    let clicked_outside = pressed && frame_no > props.edit_open_frame && pos.is_some_and(|q| !cell_hit(q));
    if clicked_outside {
        props.editing = None;
        props.select_all_pending = false;
        let initial = props.edit_initial.take();
        ctx.memory_mut(|m| m.surrender_focus(eid));
        return (initial.as_deref() != Some(text.as_str())).then_some(text);
    }
    let clicked_inside = pressed && pos.is_some_and(cell_hit);
    let was_dragging = props.drag.is_some();
    let n = text.chars().count();
    if props.select_all_pending {
        let mut st = egui::text_edit::TextEditState::load(&ctx, eid).unwrap_or_default();
        st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(n))));
        st.store(&ctx, eid);
        if ctx.memory(|m| m.has_focus(eid)) {
            props.select_all_pending = false;
        }
    }
    // Selection from the pointer, worked out against last frame's layout
    // so this frame already paints it. (Desktop only; mobile lets TextEdit
    // handle touch caret/selection directly so keyboard & taps stay responsive.)
    let mut sel: Option<(usize, usize)> = None;
    if !mobile {
        if let Some((_, galley, gpos, rect)) = props.edit_layout.clone().filter(|l| l.0 == key) {
            let char_at = |q: Pos2| {
                usize::from(galley.cursor_from_pos(q - gpos + Vec2::new(galley.rect.left(), 0.0)).index).min(n)
            };
            match (pos, props.drag) {
                (Some(q), _) if pressed && (rect.contains(q) || v.contains(q)) => {
                    let c = char_at(q);
                    let (a, b) = match props.press_count {
                        1 if shift => {
                            let anchor = egui::text_edit::TextEditState::load(&ctx, eid)
                                .and_then(|s| s.cursor.char_range())
                                .map_or(c, |r| usize::from(r.secondary.index));
                            (anchor, c)
                        }
                        1 => (c, c),
                        2 => word_bounds(&text, c),
                        _ => (0, n),
                    };
                    props.drag = Some((props.press_count, a, b));
                    sel = Some((a, b));
                }
                (Some(q), Some((mode, a, b))) if down && !pressed => {
                    let c = char_at(q);
                    sel = Some(match mode {
                        1 => (a, c),
                        2 => {
                            let (wa, wb) = word_bounds(&text, c);
                            if wa < a { (b, wa) } else { (a, wb.max(b)) }
                        }
                        _ => (0, n),
                    });
                }
                _ => {}
            }
        }
    }
    if !down {
        props.drag = None;
    }
    if let Some((a, b)) = sel {
        props.select_all_pending = false;
        let mut st = egui::text_edit::TextEditState::load(&ctx, eid).unwrap_or_default();
        st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
        st.store(&ctx, eid);
    }
    // Place the TextEdit in a child Ui over the already-allocated value cell `v`
    // (`new_child`, NOT `scope_builder`, which would advance `p.ui`'s vertical cursor
    // by an extra row height and shift every row below down while editing!).
    let mut edit_ui = p.ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("prop_edit_ui", key))
            .max_rect(v)
            .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
    );
    let out = egui::TextEdit::singleline(&mut text)
        .id(eid)
        .frame(egui::Frame::NONE)
        .font(FontId::proportional(FONT))
        .show(&mut edit_ui);
    let resp = out.response.response.clone();
    if !mobile && sel.is_none() && pressed && frame_no > props.edit_open_frame {
        if let Some(q) = pos.filter(|q| v.contains(*q) || resp.rect.contains(*q)) {
            let c = usize::from(
                out.galley
                    .cursor_from_pos(q - out.galley_pos + Vec2::new(out.galley.rect.left(), 0.0))
                    .index,
            )
            .min(n);
            let (a, b) = match props.press_count {
                1 => (c, c),
                2 => word_bounds(&text, c),
                _ => (0, n),
            };
            props.drag = Some((props.press_count, a, b));
            props.select_all_pending = false;
            let mut st = egui::text_edit::TextEditState::load(&ctx, eid).unwrap_or_default();
            st.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(a), CCursor::new(b))));
            st.store(&ctx, eid);
            ctx.request_repaint();
        }
    }
    let mouse_resp = if !mobile {
        // Sits over the edit box so egui's own click handling never runs on desktop.
        Some(
            p.ui.interact(resp.rect.union(v), eid.with("mouse"), egui::Sense::CLICK | egui::Sense::DRAG)
                .on_hover_cursor(egui::CursorIcon::Text),
        )
    } else {
        if clicked_inside || resp.clicked() {
            crate::android_bridge::show_keyboard_now();
        }
        None
    };
    props.edit_layout = Some((key.to_string(), out.galley.clone(), out.galley_pos, resp.rect));
    let mouse_active = mouse_resp
        .as_ref()
        .is_some_and(|m| m.clicked() || m.is_pointer_button_down_on() || m.dragged() || m.drag_stopped());
    let keep_focus = frame_no <= props.edit_open_frame + 1
        || props.select_all_pending
        || clicked_inside
        || was_dragging
        || mouse_active;
    if keep_focus {
        let had_focus = ctx.memory(|m| m.has_focus(eid));
        resp.request_focus();
        if !had_focus {
            ctx.request_repaint();
        }
    }
    let (enter, esc) = p.ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
    if esc {
        props.editing = None;
        props.edit_initial = None;
        props.select_all_pending = false;
        ctx.memory_mut(|m| m.surrender_focus(eid));
        return None;
    }
    if enter || (!keep_focus && resp.lost_focus()) {
        props.editing = None;
        props.select_all_pending = false;
        let initial = props.edit_initial.take();
        return (initial.as_deref() != Some(text.as_str())).then_some(text);
    }
    if mobile && v.is_positive()
        && (frame_no <= props.edit_open_frame + 2
            || props.ime_grew_this_frame
            || (!p.ui.is_rect_visible(v) && resp.changed()))
    {
        p.ui.scroll_to_rect(v.expand2(Vec2::new(0.0, 28.0)), Some(egui::Align::Center));
    }
    if keep_focus || ctx.memory(|m| m.has_focus(eid)) {
        ensure_ime_output(&ctx, if resp.rect.is_positive() { resp.rect } else { v }, p.ui.clip_rect());
    }
    props.editing = Some((key.to_string(), text));
    None
}

enum UDimSubEdit {
    Whole(UDim),
    Scale(f32),
    Offset(i32),
}

fn strip_rich_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn opt_variant_eq(a: Option<&Variant>, b: Option<&Variant>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => variant_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

fn variant_eq(a: &Variant, b: &Variant) -> bool {
    const EPS: f32 = 1e-5;
    match (a, b) {
        (Variant::Bool(x), Variant::Bool(y)) => x == y,
        (Variant::Int32(x), Variant::Int32(y)) => x == y,
        (Variant::Int64(x), Variant::Int64(y)) => x == y,
        (Variant::Float32(x), Variant::Float32(y)) => (x - y).abs() < EPS,
        (Variant::Float64(x), Variant::Float64(y)) => (x - y).abs() < 1e-5,
        (Variant::String(x), Variant::String(y)) => x == y,
        (Variant::Vector2(x), Variant::Vector2(y)) => (x.x - y.x).abs() < EPS && (x.y - y.y).abs() < EPS,
        (Variant::Vector3(x), Variant::Vector3(y)) => (x.x - y.x).abs() < EPS && (x.y - y.y).abs() < EPS && (x.z - y.z).abs() < EPS,
        (Variant::UDim(x), Variant::UDim(y)) => (x.scale - y.scale).abs() < EPS && x.offset == y.offset,
        (Variant::UDim2(x), Variant::UDim2(y)) => {
            (x.x.scale - y.x.scale).abs() < EPS && x.x.offset == y.x.offset && (x.y.scale - y.y.scale).abs() < EPS && x.y.offset == y.y.offset
        }
        (Variant::Rect(x), Variant::Rect(y)) => {
            (x.min.x - y.min.x).abs() < EPS && (x.min.y - y.min.y).abs() < EPS && (x.max.x - y.max.x).abs() < EPS && (x.max.y - y.max.y).abs() < EPS
        }
        (Variant::NumberRange(x), Variant::NumberRange(y)) => (x.min - y.min).abs() < EPS && (x.max - y.max).abs() < EPS,
        (Variant::NumberSequence(x), Variant::NumberSequence(y)) => {
            x.keypoints.len() == y.keypoints.len()
                && x.keypoints.iter().zip(y.keypoints.iter()).all(|(a, b)| {
                    (a.time - b.time).abs() < EPS
                        && (a.value - b.value).abs() < EPS
                        && (a.envelope - b.envelope).abs() < EPS
                })
        }
        (Variant::Color3(x), Variant::Color3(y)) => (x.r - y.r).abs() < 0.002 && (x.g - y.g).abs() < 0.002 && (x.b - y.b).abs() < 0.002,
        (Variant::Color3uint8(x), Variant::Color3uint8(y)) => x == y,
        (Variant::Color3(x), Variant::Color3uint8(y)) | (Variant::Color3uint8(y), Variant::Color3(x)) => {
            ((x.r * 255.0).round() as u8) == y.r && ((x.g * 255.0).round() as u8) == y.g && ((x.b * 255.0).round() as u8) == y.b
        }
        (Variant::BrickColor(x), Variant::BrickColor(y)) => x == y,
        (Variant::Enum(x), Variant::Enum(y)) => x.to_u32() == y.to_u32(),
        (Variant::Enum(x), Variant::EnumItem(y)) | (Variant::EnumItem(y), Variant::Enum(x)) => x.to_u32() == y.value,
        (Variant::EnumItem(x), Variant::EnumItem(y)) => x.value == y.value,
        (Variant::ContentId(x), Variant::ContentId(y)) => x.as_str() == y.as_str(),
        (Variant::Content(x), Variant::Content(y)) => x.as_uri() == y.as_uri(),
        (Variant::Font(x), Variant::Font(y)) => x.family == y.family && x.weight == y.weight && x.style == y.style,
        (Variant::Ref(x), Variant::Ref(y)) => x == y,
        _ => a == b,
    }
}

/// Whether an editable property differs from its class default in the
/// reflection database (Studio bolds modified property names).
fn is_non_default(class: &str, name: &str, value: &Variant, ro: bool) -> bool {
    if ro || matches!(name, "ClassName" | "Parent" | "UniqueId" | "IsInSandbox") {
        return false;
    }
    if name == "Name" {
        return matches!(value, Variant::String(s) if s != class);
    }
    let Some(def) = doc::class_default(class, name) else {
        return false;
    };
    !variant_eq(value, &def)
}

/// A property with no stored value and no default in the reflection
/// database (IgnoreGuiInset, AbsoluteSize, Folder.IconTint…): the empty value of its type.
fn typed_empty(class: &str, prop: &str) -> Option<Variant> {
    use rbx_dom_weak::types::VariantType as T;
    let db = doc::db();
    if let Some(desc) = db.classes.get(class) {
        if let Some(dt) = db.superclasses_iter(desc).find_map(|c| Some(&c.properties.get(prop)?.data_type)) {
            return match dt {
                rbx_reflection::DataType::Enum(_) => Some(Variant::Enum(Enum::from_u32(0))),
                rbx_reflection::DataType::Value(ty) => Some(match ty {
                    T::Bool => Variant::Bool(false),
                    T::Float32 => Variant::Float32(0.0),
                    T::Float64 => Variant::Float64(0.0),
                    T::Int32 => Variant::Int32(0),
                    T::Int64 => Variant::Int64(0),
                    T::String => Variant::String(String::new()),
                    T::Vector2 => Variant::Vector2(Vector2::new(0.0, 0.0)),
                    T::Vector3 => Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0)),
                    T::UDim => Variant::UDim(UDim::new(0.0, 0)),
                    T::UDim2 => Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0))),
                    T::Rect => Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0))),
                    T::NumberRange => Variant::NumberRange(NumberRange::new(0.0, 0.0)),
                    T::NumberSequence => Variant::NumberSequence(NumberSequence {
                        keypoints: vec![NumberSequenceKeypoint::new(0.0, 0.0, 0.0), NumberSequenceKeypoint::new(1.0, 0.0, 0.0)],
                    }),
                    T::ColorSequence => Variant::ColorSequence(ColorSequence {
                        keypoints: vec![
                            ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                            ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
                        ],
                    }),
                    T::Color3 => Variant::Color3(Color3::new(1.0, 1.0, 1.0)),
                    T::Font => Variant::Font(RbxFont::regular("rbxasset://fonts/families/SourceSansPro.json")),
                    T::Ref => Variant::Ref(Ref::none()),
                    T::Content => Variant::Content(rbx_dom_weak::types::Content::from(String::new())),
                    T::ContentId => Variant::ContentId(String::new().into()),
                    _ => return None,
                }),
                _ => None,
            };
        }
    }
    // Fall back to the Studio API dump when rbx_reflection_database predates the property
    // (e.g. Folder.IconTint: Color3).
    let api = rustudio_core::api::get()?;
    let mut cur = Some(class);
    while let Some(c) = cur {
        let k = api.classes.get(c)?;
        if let Some(m) = k.members.get(prop) {
            let (cat, ty_name) = m.value_type.as_ref().map(|(a, b)| (a.as_str(), b.as_str()))?;
            return match (cat, ty_name) {
                ("Enum", _) => Some(Variant::Enum(Enum::from_u32(0))),
                ("Class", _) => Some(Variant::Ref(Ref::none())),
                ("Primitive", "bool") => Some(Variant::Bool(false)),
                ("Primitive", "float") => Some(Variant::Float32(0.0)),
                ("Primitive", "double") => Some(Variant::Float64(0.0)),
                ("Primitive", "int") => Some(Variant::Int32(0)),
                ("Primitive", "int64") => Some(Variant::Int64(0)),
                ("Primitive", "string") => Some(Variant::String(String::new())),
                ("DataType", "Color3") => Some(Variant::Color3(Color3::new(1.0, 1.0, 1.0))),
                ("DataType", "Vector2") => Some(Variant::Vector2(Vector2::new(0.0, 0.0))),
                ("DataType", "Vector3") => Some(Variant::Vector3(rbx_dom_weak::types::Vector3::new(0.0, 0.0, 0.0))),
                ("DataType", "UDim") => Some(Variant::UDim(UDim::new(0.0, 0))),
                ("DataType", "UDim2") => Some(Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)))),
                ("DataType", "Rect") => Some(Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0)))),
                ("DataType", "NumberRange") => Some(Variant::NumberRange(NumberRange::new(0.0, 0.0))),
                ("DataType", "NumberSequence") => Some(Variant::NumberSequence(NumberSequence {
                    keypoints: vec![NumberSequenceKeypoint::new(0.0, 0.0, 0.0), NumberSequenceKeypoint::new(1.0, 0.0, 0.0)],
                })),
                ("DataType", "ColorSequence") => Some(Variant::ColorSequence(ColorSequence {
                    keypoints: vec![
                        ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 1.0, 1.0)),
                        ColorSequenceKeypoint::new(1.0, Color3::new(1.0, 1.0, 1.0)),
                    ],
                })),
                ("DataType", "Font") => Some(Variant::Font(RbxFont::regular("rbxasset://fonts/families/SourceSansPro.json"))),
                ("DataType", "Content") => Some(Variant::Content(rbx_dom_weak::types::Content::from(String::new()))),
                ("DataType", "ContentId") => Some(Variant::ContentId(String::new().into())),
                _ => None,
            };
        }
        cur = k.superclass.as_deref();
    }
    None
}

/// Studio's single-number UDim heuristic: `|v| <= 1.0` or containing `'.'` is treated as Scale;
/// integer values with `|v| > 1.0` (e.g. `"100"`, `"-20"`) are Offset.
fn parse_udim_single(tok: &str) -> Option<UDim> {
    let tok = tok.trim().trim_matches(['{', '}', '[', ']']).trim();
    let v: f32 = tok.parse().ok()?;
    if v.abs() <= 1.0 || tok.contains('.') {
        Some(UDim::new(v, 0))
    } else {
        Some(UDim::new(0.0, v.round() as i32))
    }
}

fn normalize_asset_uri(t: &str) -> String {
    let t = t.trim();
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        format!("rbxassetid://{t}")
    } else {
        t.to_string()
    }
}

/// The enum type of `class.prop` from the reflection database.
fn enum_type_of(class: &str, prop: &str) -> Option<String> {
    let db = doc::db();
    let desc = db.classes.get(class)?;
    db.superclasses_iter(desc).find_map(|c| match &c.properties.get(prop)?.data_type {
        rbx_reflection::DataType::Enum(e) => Some(e.to_string()),
        _ => None,
    })
}

/// Parses typed text back into a value of the same kind.
fn parse_like(old: &Variant, raw: &str) -> Option<Variant> {
    // Preserve leading/trailing spaces and newlines for String properties.
    if matches!(old, Variant::String(_)) {
        return Some(Variant::String(raw.to_string()));
    }
    let t = raw.trim();
    Some(match old {
        Variant::Int32(_) => Variant::Int32(t.parse::<f64>().ok().filter(|v| v.is_finite())?.round() as i32),
        Variant::Int64(_) => Variant::Int64(t.parse::<f64>().ok().filter(|v| v.is_finite())?.round() as i64),
        Variant::Float32(_) => Variant::Float32(t.parse::<f32>().ok().filter(|v| v.is_finite())?),
        Variant::Float64(_) => Variant::Float64(t.parse::<f64>().ok().filter(|v| v.is_finite())?),
        Variant::Vector2(_) => {
            let p = parse_nums(t, 2)?;
            Variant::Vector2(Vector2::new(p[0], p[1]))
        }
        Variant::Vector2int16(_) => {
            let p = parse_nums(t, 2)?;
            Variant::Vector2int16(Vector2int16::new(p[0].round() as i16, p[1].round() as i16))
        }
        Variant::Vector3int16(_) => {
            let p = parse_nums(t, 3)?;
            Variant::Vector3int16(Vector3int16::new(p[0].round() as i16, p[1].round() as i16, p[2].round() as i16))
        }
        // Studio UDimComponentItem::parse:
        // 1 number -> Scale if |v| <= 1 or contains '.', else Offset;
        // 2 numbers -> "scale, offset".
        Variant::UDim(_) => {
            let toks: Vec<&str> = t.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
            match toks.len() {
                1 => Variant::UDim(parse_udim_single(toks[0])?),
                2 => {
                    let s: f32 = toks[0].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    let o: f32 = toks[1].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    Variant::UDim(UDim::new(s, o.round() as i32))
                }
                _ => return None,
            }
        }
        // Studio UDim2PropertyItem::parse:
        // 1 number -> same UDim (Scale if |v|<=1 or '.', else Offset) on X and Y;
        // 2 numbers starting with '{' -> single UDim {s, o} applied to X and Y;
        // 2 numbers without '{' -> X and Y each parsed by the single-number rule
        //   (so "0.5, 10" gives {0.5, 0},{0, 10}; "100, 200" gives {0, 100},{0, 200});
        // 4 numbers -> "{xs, xo},{ys, yo}" (braces optional).
        Variant::UDim2(_) => {
            let toks: Vec<&str> = t.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
            match toks.len() {
                1 => {
                    let u = parse_udim_single(toks[0])?;
                    Variant::UDim2(UDim2::new(u, u))
                }
                2 if t.starts_with('{') => {
                    let s: f32 = toks[0].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    let o: f32 = toks[1].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    let u = UDim::new(s, o.round() as i32);
                    Variant::UDim2(UDim2::new(u, u))
                }
                2 => Variant::UDim2(UDim2::new(parse_udim_single(toks[0])?, parse_udim_single(toks[1])?)),
                4 => {
                    let p = parse_nums(t, 4)?;
                    Variant::UDim2(UDim2::new(UDim::new(p[0], p[1].round() as i32), UDim::new(p[2], p[3].round() as i32)))
                }
                _ => return None,
            }
        }
        // Studio RectPropertyItem::parse:
        // 1 number v -> (0, 0, v, v); 2 numbers x, y -> (0, 0, x, y);
        // 4 numbers -> (x0, y0, x1, y1), normalized so min <= max.
        Variant::Rect(_) => {
            let toks: Vec<&str> = t.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).collect();
            let (x0, y0, x1, y1) = match toks.len() {
                1 => {
                    let v: f32 = toks[0].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    (0.0, 0.0, v, v)
                }
                2 => {
                    let x: f32 = toks[0].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    let y: f32 = toks[1].trim_matches(['{', '}', '[', ']']).trim().parse().ok()?;
                    (0.0, 0.0, x, y)
                }
                4 => {
                    let p = parse_nums(t, 4)?;
                    (p[0], p[1], p[2], p[3])
                }
                _ => return None,
            };
            Variant::Rect(RbxRect::new(
                Vector2::new(x0.min(x1), y0.min(y1)),
                Vector2::new(x0.max(x1), y0.max(y1)),
            ))
        }
        // Studio NumberRangePropertyItem:
        // "min, max" (or "min max" / "(min, max)") or single number "v" -> (v, v).
        Variant::NumberRange(_) => {
            let trimmed = t.trim().trim_matches(|c| c == '(' || c == ')');
            let nums: Vec<f32> = trimmed
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|x| !x.is_empty())
                .map(|x| x.parse::<f32>().ok())
                .collect::<Option<_>>()?;
            match nums.len() {
                1 => Variant::NumberRange(NumberRange::new(nums[0], nums[0])),
                2 => Variant::NumberRange(NumberRange::new(nums[0].min(nums[1]), nums[0].max(nums[1]))),
                _ => return None,
            }
        }
        // NumberSequence: single number -> constant sequence; two numbers -> linear ramp 0..1.
        Variant::NumberSequence(_) => {
            let nums: Vec<f32> = t
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|x| !x.is_empty())
                .map(|x| x.parse::<f32>().ok().filter(|v| v.is_finite()))
                .collect::<Option<_>>()?;
            match nums.len() {
                1 => Variant::NumberSequence(NumberSequence {
                    keypoints: vec![
                        NumberSequenceKeypoint::new(0.0, nums[0], 0.0),
                        NumberSequenceKeypoint::new(1.0, nums[0], 0.0),
                    ],
                }),
                2 => Variant::NumberSequence(NumberSequence {
                    keypoints: vec![
                        NumberSequenceKeypoint::new(0.0, nums[0], 0.0),
                        NumberSequenceKeypoint::new(1.0, nums[1], 0.0),
                    ],
                }),
                _ => return None,
            }
        }
        // ColorSequence: "r, g, b" -> constant 2-stop color sequence.
        Variant::ColorSequence(_) => {
            let n = parse_nums(t, 3)?;
            let c = [n[0].clamp(0.0, 255.0) as u8, n[1].clamp(0.0, 255.0) as u8, n[2].clamp(0.0, 255.0) as u8];
            color_variant(old, c)
        }
        Variant::ContentId(_) => Variant::ContentId(normalize_asset_uri(t).into()),
        Variant::Content(_) => Variant::Content(rbx_dom_weak::types::Content::from(normalize_asset_uri(t))),
        _ => return None,
    })
}

fn ref_value_accepts_in_doc(
    doc: &doc::Document,
    prop: &str,
    targets: &[Ref],
    expected_class: &str,
    candidate: Ref,
) -> bool {
    let Some(class) = doc.class_of(candidate) else {
        return false;
    };
    if !doc::is_a(&class, expected_class) {
        return false;
    }
    if prop == "Parent" {
        // Reject reparenting an instance into itself or any of its descendants.
        if targets.iter().any(|&t| t == candidate || doc.is_ancestor(t, candidate)) {
            return false;
        }
    }
    true
}

fn collision_fidelity_prop_changes(
    doc: &doc::Document,
    sel: &[Ref],
    e: Enum,
) -> Vec<(Ref, rbx_dom_weak::Ustr, Variant)> {
    let doc_dir = doc.path.as_deref().and_then(|p| p.parent());
    let fid = e.to_u32();
    let mut changes = Vec::new();
    for &r in sel {
        let Some(c) = doc.class_of(r) else {
            continue;
        };
        if !has_prop(&c, "CollisionFidelity") {
            continue;
        }
        changes.push((r, ustr("CollisionFidelity"), Variant::Enum(e)));
        if !doc::is_a(&c, "MeshPart") {
            continue;
        }
        let size = match doc.prop(r, "InitialSize").or_else(|| doc.prop(r, "Size")) {
            Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
            _ => Vec3::ONE,
        };
        let cfg = if fid == rustudio_physics::physics_mesh::FIDELITY_BOX {
            Some(rustudio_physics::physics_mesh::build_box_physical_config(size))
        } else {
            let mesh_id = doc::content_string(doc.prop(r, "MeshId"))
                .filter(|s| !s.is_empty())
                .or_else(|| doc::content_string(doc.prop(r, "MeshContent")).filter(|s| !s.is_empty()));
            mesh_id
                .as_deref()
                .and_then(|id| rustudio_core::assets::cached_bytes(id, doc_dir))
                .and_then(|bytes| rustudio_core::mesh::parse(&bytes).ok())
                .map(|m| rustudio_physics::physics_mesh::build_physical_config(&m.positions, size, fid))
        };
        if let Some(cfg) = cfg {
            for (k, v) in cfg.dom_properties() {
                changes.push((r, k, v));
            }
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    #[test]
    fn camera_properties_edit_the_view_and_preserve_other_cameras() {
        use super::{Edit, Frame, Variant, Vec3};
        use egui::{Event, Key, Modifiers};
        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        let camera = ed.game.doc.ensure_current_camera().unwrap();
        ed.game.doc.selection = vec![camera];
        let before = ed.game.cam.pos;
        let frame = |ed: &mut crate::app::Editor, events| {
            ed.game.frame_no += 1;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 900.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| ed.properties_ui(ui)).textures_delta.clear();
        };
        frame(ed, vec![]);
        for key in ["CFrame.Position", "CFrame.Orientation", "Focus.Position", "Focus.Orientation"] {
            assert!(ed.props.row_rects.contains_key(key), "missing {key}");
        }
        let row = ed.props.row_rects["CFrame.Position"];
        let pos = egui::pos2(row.right() - 32.0, row.center().y);
        for pressed in [true, false] {
            frame(ed, vec![Event::PointerMoved(pos), Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: Modifiers::NONE,
            }]);
        }
        assert!(ed.props.editing_active());
        frame(ed, vec![]);
        frame(ed, vec![Event::Text("3, 8, -4".into()), Event::Key {
            key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
        }]);
        let pos = Vec3::new(3.0, 8.0, -4.0);
        assert_eq!(ed.game.cam.pos, pos);
        ed.undo();
        assert_eq!(ed.game.cam.pos, before);
        ed.redo();
        assert_eq!(ed.game.cam.pos, pos);

        let roll = Vec3::new(0.0, 0.0, 90.0);
        ed.apply_prop_edits(&[camera], camera, vec![
            Edit::Frame(Frame::CameraCFrame, None, Some(roll)),
            Edit::FrameAxis(Frame::CameraFocus, true, 1, 12.0),
            Edit::Frame(Frame::CameraFocus, None, Some(roll)),
            Edit::Prop("FieldOfView".into(), Variant::Float32(55.0)),
        ]);
        assert!(ed.game.cam.right().abs_diff_eq(Vec3::Y, 1e-5));
        assert_eq!(ed.game.cam.focus.y, 12.0);
        assert_eq!(ed.game.cam.fov_deg, 55.0);
        ed.game.sync_camera_to_doc();
        let focus = super::cf_of(ed.game.doc.prop(camera, "Focus")).unwrap();
        assert!(focus.rot.x_axis.abs_diff_eq(Vec3::Y, 1e-5));

        let ws = ed.game.doc.workspace().unwrap();
        let other = ed.game.doc.insert(ws, rbx_dom_weak::InstanceBuilder::new("Camera"));
        ed.apply_prop_edits(&[other], other, vec![Edit::Frame(Frame::CameraCFrame, Some(Vec3::X), None)]);
        assert_eq!(ed.frame_value(other, Frame::CameraCFrame).unwrap().pos, Vec3::X);
        assert_eq!(ed.game.cam.pos, pos);
    }

    /// Attachment Axis / SecondaryAxis edits turn the frame the same way the
    /// Lua runtime does (runtime.rs): Axis = new X, Y kept perpendicular; a
    /// SecondaryAxis parallel to X is ignored; Z = X × Y.
    #[test]
    fn attachment_axis_edits_turn_the_frame() {
        use glam::{Mat3, Vec3};
        let id = Mat3::IDENTITY;
        let x = Vec3::X;
        let y = Vec3::Y;

        // Axis to +Y: X = +Y, the old Y is parallel so Z (0,0,1) × X gives
        // the new Y = (-1, 0, 0), and Z = X × Y = (0, 0, 1).
        let r = super::attachment_rot_after_axis(id, y, false);
        assert!((r.x_axis - y).length() < 1e-5);
        assert!((r.y_axis - Vec3::new(-1.0, 0.0, 0.0)).length() < 1e-5);
        assert!((r.z_axis - Vec3::new(0.0, 0.0, 1.0)).length() < 1e-5);

        // Axis (-1, 0, 0): X flips, Y stays +Y, Z flips (still right-handed).
        let r = super::attachment_rot_after_axis(id, -x, false);
        assert!((r.x_axis + x).length() < 1e-5);
        assert!((r.y_axis - y).length() < 1e-5);
        assert!((r.z_axis + Vec3::Z).length() < 1e-5);

        // SecondaryAxis (-1, 0, 0) is parallel to X: no change.
        let r = super::attachment_rot_after_axis(id, -x, true);
        assert!((r.x_axis - x).length() < 1e-5);
        assert!((r.y_axis - y).length() < 1e-5);

        // SecondaryAxis (0, 0, 1): Y becomes +Z, Z = X × Y = -Y.
        let r = super::attachment_rot_after_axis(id, Vec3::Z, true);
        assert!((r.y_axis - Vec3::Z).length() < 1e-5);
        assert!((r.z_axis + y).length() < 1e-5);

        // A zero vector changes nothing.
        assert_eq!(super::attachment_rot_after_axis(id, Vec3::ZERO, false), id);
        assert_eq!(super::attachment_rot_after_axis(id, Vec3::ZERO, true), id);

        // A rotated starting frame: the new X is the vector, Y perpendicular.
        let start = Mat3::from_rotation_y(0.7);
        let v = Vec3::new(0.3, 1.0, -0.2).normalize();
        let r = super::attachment_rot_after_axis(start, v, false);
        assert!((r.x_axis - v).length() < 1e-5);
        assert!(r.y_axis.dot(v).abs() < 1e-5);
        assert!((r.x_axis.cross(r.y_axis) - r.z_axis).length() < 1e-5);
    }

    #[test]
    fn single_number_fills_vector() {
        assert_eq!(super::parse_nums("0", 3), Some(vec![0.0; 3]));
        assert_eq!(super::parse_nums(" 2.5 ", 2), Some(vec![2.5; 2]));
        assert_eq!(super::parse_nums("1, 2, 3", 3), Some(vec![1.0, 2.0, 3.0]));
        assert_eq!(super::parse_nums("1, 2", 3), None);
        assert_eq!(super::parse_nums("1, x, 3", 3), None);
    }

    #[test]
    fn udim2_round_trips_studio_text() {
        use rbx_dom_weak::types::{UDim, UDim2, Variant};
        let old = Variant::UDim2(UDim2::new(UDim::new(0.0, 0), UDim::new(0.0, 0)));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "{0.5, 10},{1, -20}") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.5, 10, 1.0, -20));
        assert_eq!(super::value_text(&rustudio_core::doc::Document::new_place(), &Variant::UDim2(u)), "{0.5, 10},{1, -20}");
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "{0.5, 10}, {1, -20}") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.5, 10, 1.0, -20));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "0.25,0,0.75,4") else { panic!() };
        assert_eq!((u.x.scale, u.y.scale, u.y.offset), (0.25, 0.75, 4));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "0.5") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.5, 0, 0.5, 0));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "1") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (1.0, 0, 1.0, 0));
        // Studio: integer with |v| > 1 is Offset, float with '.' is Scale.
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "100") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.0, 100, 0.0, 100));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "2.5") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (2.5, 0, 2.5, 0));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "0.5, 10") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.5, 0, 0.0, 10));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "100, 200") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.0, 100, 0.0, 200));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "{0.5, 10}") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.5, 10, 0.5, 10));
        let Some(Variant::UDim2(u)) = super::parse_like(&old, "0.25, 0.75") else { panic!() };
        assert_eq!((u.x.scale, u.x.offset, u.y.scale, u.y.offset), (0.25, 0, 0.75, 0));
        assert!(super::parse_like(&old, "1, 2, 3").is_none());
        let u_old = Variant::UDim(UDim::new(0.0, 0));
        let Some(Variant::UDim(u)) = super::parse_like(&u_old, "0.5") else { panic!() };
        assert_eq!((u.scale, u.offset), (0.5, 0));
        let Some(Variant::UDim(u)) = super::parse_like(&u_old, "100") else { panic!() };
        assert_eq!((u.scale, u.offset), (0.0, 100));
        let Some(Variant::UDim(u)) = super::parse_like(&u_old, "0, 8") else { panic!() };
        assert_eq!(u.offset, 8);
    }

    #[test]
    fn gui_property_parsers_and_subedits_match_studio() {
        use rbx_dom_weak::types::{
            Color3, ColorSequence, ColorSequenceKeypoint, Font as RbxFont, FontStyle, FontWeight, NumberRange,
            NumberSequence, NumberSequenceKeypoint, Rect as RbxRect, UDim, UDim2, Variant, Vector2,
        };
        let doc = rustudio_core::doc::Document::new_place();

        // Rect 
        let r_old = Variant::Rect(RbxRect::new(Vector2::new(0.0, 0.0), Vector2::new(0.0, 0.0)));
        let Some(Variant::Rect(r)) = super::parse_like(&r_old, "10") else { panic!() };
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.0, 0.0, 10.0, 10.0));
        let Some(Variant::Rect(r)) = super::parse_like(&r_old, "10, 20") else { panic!() };
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (0.0, 0.0, 10.0, 20.0));
        let Some(Variant::Rect(r)) = super::parse_like(&r_old, "20, 10, 5, 30") else { panic!() };
        assert_eq!((r.min.x, r.min.y, r.max.x, r.max.y), (5.0, 10.0, 20.0, 30.0));
        assert_eq!(super::value_text(&doc, &Variant::Rect(r)), "5, 10, 20, 30");

        // NumberRange 
        let nr_old = Variant::NumberRange(NumberRange::new(0.0, 0.0));
        let Some(Variant::NumberRange(nr)) = super::parse_like(&nr_old, "5") else { panic!() };
        assert_eq!((nr.min, nr.max), (5.0, 5.0));
        let Some(Variant::NumberRange(nr)) = super::parse_like(&nr_old, "10, 3") else { panic!() };
        assert_eq!((nr.min, nr.max), (3.0, 10.0));
        assert_eq!(super::value_text(&doc, &Variant::NumberRange(nr)), "3, 10");
        let Some(Variant::NumberRange(nr)) = super::parse_like(&nr_old, "(2, 8)") else { panic!() };
        assert_eq!((nr.min, nr.max), (2.0, 8.0));

        // NumberSequence 
        let ns_old = Variant::NumberSequence(NumberSequence { keypoints: vec![] });
        let Some(ns) = super::parse_like(&ns_old, "0.5") else { panic!() };
        assert_eq!(super::value_text(&doc, &ns), "0.5");
        let ramp = Variant::NumberSequence(NumberSequence {
            keypoints: vec![NumberSequenceKeypoint::new(0.0, 0.0, 0.0), NumberSequenceKeypoint::new(1.0, 1.0, 0.0)],
        });
        assert_eq!(super::value_text(&doc, &ramp), "<NumberSequence>");

        // ColorSequence 
        let cs_old = Variant::ColorSequence(ColorSequence { keypoints: vec![] });
        let Some(cs) = super::parse_like(&cs_old, "255, 0, 128") else { panic!() };
        assert_eq!(super::value_text(&doc, &cs), "[255, 0, 128]");
        let grad = Variant::ColorSequence(ColorSequence {
            keypoints: vec![
                ColorSequenceKeypoint::new(0.0, Color3::new(1.0, 0.0, 0.0)),
                ColorSequenceKeypoint::new(1.0, Color3::new(0.0, 0.0, 1.0)),
            ],
        });
        assert_eq!(super::value_text(&doc, &grad), "<ColorSequence>");

        // String preserves leading/trailing whitespace and newlines
        let s_old = Variant::String(String::new());
        assert_eq!(super::parse_like(&s_old, "  hello\nworld "), Some(Variant::String("  hello\nworld ".into())));

        // Content / ContentId auto-prefixes bare numeric asset IDs
        let cid_old = Variant::ContentId(String::new().into());
        assert_eq!(super::parse_like(&cid_old, "123456"), Some(Variant::ContentId("rbxassetid://123456".into())));
        assert_eq!(super::parse_like(&cid_old, ""), Some(Variant::ContentId("".into())));

        // Multi-selection SubEdit preserves untouched components
        let u2 = Variant::UDim2(UDim2::new(UDim::new(0.5, 10), UDim::new(1.0, -20)));
        let Some(Variant::UDim2(u2_next)) = super::SubEdit::UDim2XOffset(42).apply(&u2) else { panic!() };
        assert_eq!((u2_next.x.scale, u2_next.x.offset, u2_next.y.scale, u2_next.y.offset), (0.5, 42, 1.0, -20));

        // Font SubEdit
        let f = Variant::Font(RbxFont::regular("rbxasset://fonts/families/SourceSansPro.json"));
        let Some(Variant::Font(f2)) = super::SubEdit::FontWeight(FontWeight::Bold).apply(&f) else { panic!() };
        assert_eq!(f2.weight, FontWeight::Bold);
        assert_eq!(f2.style, FontStyle::Normal);

        // Non-default bold detection
        assert!(!super::is_non_default("Frame", "BackgroundTransparency", &Variant::Float32(0.0), false));
        assert!(super::is_non_default("Frame", "BackgroundTransparency", &Variant::Float32(0.5), false));
        assert!(!super::is_non_default("Frame", "AbsoluteSize", &Variant::Vector2(Vector2::new(100.0, 100.0)), true));
        assert!(!super::is_non_default("Lighting", "ClockTime", &Variant::Float32(14.0), false));
        assert!(super::is_non_default("Lighting", "ClockTime", &Variant::Float32(9.0), false));
    }

    /// Regression test: clicking a value cell (e.g. Position) must focus the
    /// TextEdit with ALL text selected on the very next frame so typing
    /// immediately replaces the entire value, matching Studio.
    #[test]
    fn text_cell_selects_all_on_click() {
        let mut props = super::PropertiesState::default();
        let ctx = egui::Context::default();
        let key = "Position";
        let initial = "{0, 100},{0, 200}";
        let eid = egui::Id::new(("prop_edit", key));
        let cell_rect = egui::Rect::from_min_size(egui::pos2(120.0, 40.0), egui::vec2(180.0, 20.0));

        // Frame 1: user clicks the value cell.
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            let out = super::text_cell_on(&mut props, 1, &mut p, key, cell_rect, initial, false, true);
            assert!(out.is_none());
        }).textures_delta.clear();

        // Frame 2: TextEdit renders — must already have focus AND select-all range!
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            let out = super::text_cell_on(&mut props, 2, &mut p, key, cell_rect, initial, false, false);
            assert!(out.is_none());
        }).textures_delta.clear();
        assert!(ctx.memory(|m| m.has_focus(eid)), "TextEdit must be focused after clicking cell");
        let range = egui::text_edit::TextEditState::load(&ctx, eid)
            .and_then(|s| s.cursor.char_range())
            .expect("TextEdit must have a cursor range");
        let sorted = range.as_sorted_char_range();
        assert_eq!(
            (usize::from(sorted.start), usize::from(sorted.end)),
            (0, initial.chars().count()),
            "all text must be selected on open"
        );

        // Frame 3: typing "1" + Enter replaces the entire selection instead of appending.
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Text("1".into()));
        input.events.push(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut committed = None;
        ctx.run_ui(input, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            committed = super::text_cell_on(&mut props, 3, &mut p, key, cell_rect, initial, false, false);
        }).textures_delta.clear();
        assert_eq!(committed.as_deref(), Some("1"));
    }

    /// Regression test: clicking a value cell selects all text, and then
    /// clicking inside the highlighted box places the caret where clicked
    /// and keeps focus across mouse release so typing inserts at that caret.
    #[test]
    fn text_cell_second_click_places_caret_and_keeps_focus() {
        let mut props = super::PropertiesState::default();
        let ctx = egui::Context::default();
        let key = "Name";
        let initial = "MyLongPartName";
        let eid = egui::Id::new(("prop_edit", key));
        let cell_rect = egui::Rect::from_min_size(egui::pos2(120.0, 40.0), egui::vec2(180.0, 20.0));

        // Frame 1: opening click (press + release modeled by clicked=true).
        let mut open_input = egui::RawInput::default();
        open_input.time = Some(1.0);
        ctx.run_ui(open_input, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 1, &mut p, key, cell_rect, initial, false, true).is_none());
        })
        .textures_delta
        .clear();

        // Frame 2: TextEdit renders with all text selected and caches layout.
        let mut idle = egui::RawInput::default();
        idle.time = Some(1.05);
        ctx.run_ui(idle, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 2, &mut p, key, cell_rect, initial, false, false).is_none());
        })
        .textures_delta
        .clear();
        let (_, galley, gpos, _) = props.edit_layout.clone().expect("edit_layout cached");
        // Aim squarely at character index 6 ('P' in "MyLongPartName").
        let target_idx = 6usize;
        let target_pos = gpos + galley.pos_from_cursor(egui::text::CCursor::new(target_idx)).center().to_vec2();

        // Frame 3: mouse press inside the highlighted box (even within 0.4s of open).
        let mut press = egui::RawInput::default();
        press.time = Some(1.15);
        press.events.push(egui::Event::PointerMoved(target_pos));
        press.events.push(egui::Event::PointerButton {
            pos: target_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        ctx.run_ui(press, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 3, &mut p, key, cell_rect, initial, false, false).is_none());
        })
        .textures_delta
        .clear();

        // Frame 4: mouse release at the same spot — must NOT lose focus or commit!
        let mut release = egui::RawInput::default();
        release.time = Some(1.20);
        release.events.push(egui::Event::PointerMoved(target_pos));
        release.events.push(egui::Event::PointerButton {
            pos: target_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        ctx.run_ui(release, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            let out = super::text_cell_on(&mut props, 4, &mut p, key, cell_rect, initial, false, false);
            assert!(out.is_none(), "mouse release inside cell must not commit/close edit");
        })
        .textures_delta
        .clear();
        assert!(props.editing.is_some(), "must remain in edit mode after clicking inside box");
        assert!(ctx.memory(|m| m.has_focus(eid)), "TextEdit must keep focus after click release");

        // Frame 5: subsequent frame must still keep focus and caret at target_idx.
        let mut after = egui::RawInput::default();
        after.time = Some(1.25);
        after.events.push(egui::Event::PointerMoved(target_pos));
        ctx.run_ui(after, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 5, &mut p, key, cell_rect, initial, false, false).is_none());
        })
        .textures_delta
        .clear();
        assert!(ctx.memory(|m| m.has_focus(eid)), "TextEdit must still be focused on following frame");
        let range = egui::text_edit::TextEditState::load(&ctx, eid)
            .and_then(|s| s.cursor.char_range())
            .expect("TextEdit must have a cursor range");
        let sorted = range.as_sorted_char_range();
        assert_eq!(
            usize::from(sorted.start),
            usize::from(sorted.end),
            "click inside highlighted box must collapse selection to a caret"
        );
        let caret = usize::from(sorted.start);
        assert!(
            caret.abs_diff(target_idx) <= 1,
            "caret should land near clicked index {target_idx}, got {caret}"
        );

        // Frame 6: typing "_" + Enter inserts at the caret instead of replacing the whole text.
        let mut type_in = egui::RawInput::default();
        type_in.time = Some(1.30);
        type_in.events.push(egui::Event::Text("_".into()));
        type_in.events.push(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut committed = None;
        ctx.run_ui(type_in, |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            committed = super::text_cell_on(&mut props, 6, &mut p, key, cell_rect, initial, false, false);
        })
        .textures_delta
        .clear();
        let mut expected = initial.to_string();
        expected.insert(caret, '_');
        assert_eq!(committed.as_deref(), Some(expected.as_str()));
    }

    #[test]
    fn numbers_like_studio() {
        assert_eq!(super::fmt_num(0.5), "0.5");
        assert_eq!(super::fmt_num(41.7330001), "41.733");
        assert_eq!(super::fmt_num(100000.0), "100000");
        assert_eq!(super::fmt_num(-0.0001), "0");
        assert_eq!(super::fmt_v3(glam::Vec3::new(4.0, 1.2, 2.0)), "4, 1.2, 2");
    }

    #[test]
    fn expected_ref_class_reads_api_dump() {
        assert_eq!(super::expected_ref_class("Part", "Parent"), "Instance");
        if rustudio_core::api::get().is_some() {
            assert_eq!(super::expected_ref_class("WeldConstraint", "Part0"), "BasePart");
            assert_eq!(super::expected_ref_class("Beam", "Attachment0"), "Attachment");
            assert_eq!(super::expected_ref_class("Model", "PrimaryPart"), "BasePart");
        }
    }

    #[test]
    fn ref_value_accepts_checks_class_and_parent_cycles() {
        use rbx_dom_weak::InstanceBuilder;
        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("P"));
        let att = doc.dom.insert(part, InstanceBuilder::new("Attachment").with_name("A"));
        let rope = doc.dom.insert(part, InstanceBuilder::new("RopeConstraint").with_name("R"));
        let folder = doc.dom.insert(ws, InstanceBuilder::new("Folder").with_name("F"));

        // Attachment1 accepts Attachment, rejects Part/Folder.
        assert!(super::ref_value_accepts_in_doc(&doc, "Attachment1", &[rope], "Attachment", att));
        assert!(!super::ref_value_accepts_in_doc(&doc, "Attachment1", &[rope], "Attachment", part));
        assert!(!super::ref_value_accepts_in_doc(&doc, "Attachment1", &[rope], "Attachment", folder));

        // Parent rejects self and descendants, accepts unrelated Folder.
        assert!(!super::ref_value_accepts_in_doc(&doc, "Parent", &[part], "Instance", part));
        assert!(!super::ref_value_accepts_in_doc(&doc, "Parent", &[part], "Instance", att));
        assert!(super::ref_value_accepts_in_doc(&doc, "Parent", &[part], "Instance", folder));
    }

    #[test]
    fn collision_fidelity_updates_physical_config_data() {
        use rbx_dom_weak::types::{Enum, Variant, Vector3};
        use rbx_dom_weak::InstanceBuilder;
        use rustudio_physics::physics_mesh::{
            self, Geometry, FIDELITY_BOX, FIDELITY_DEFAULT, FIDELITY_HULL, FIDELITY_PRECISE,
        };

        let mut doc = rustudio_core::doc::Document::new_place();
        let ws = doc.workspace().unwrap();
        let mesh_id = "rbxtemp://test-prop-fidelity-lprism";
        rustudio_core::assets::register_generated(
            mesh_id,
            rustudio_physics::collision::l_prism_obj().into_bytes(),
        );
        let mp = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("L")
                .with_property("MeshId", Variant::ContentId(mesh_id.into()))
                .with_property("InitialSize", Variant::Vector3(Vector3::new(8.0, 8.0, 8.0)))
                .with_property("Size", Variant::Vector3(Vector3::new(8.0, 8.0, 8.0))),
        );

        for fid in [FIDELITY_BOX, FIDELITY_HULL, FIDELITY_DEFAULT, FIDELITY_PRECISE] {
            let changes = super::collision_fidelity_prop_changes(&doc, &[mp], Enum::from_u32(fid));
            let map: std::collections::HashMap<_, _> =
                changes.into_iter().map(|(_, k, v)| (k.as_str().to_string(), v)).collect();
            assert_eq!(map.get("CollisionFidelity"), Some(&Variant::Enum(Enum::from_u32(fid))));
            let Some(Variant::SharedString(ss)) = map.get("PhysicalConfigData") else {
                panic!("missing PhysicalConfigData for fid={fid}");
            };
            let decoded = physics_mesh::decode(ss.data()).expect("decode PhysicalConfigData");
            if fid == FIDELITY_BOX {
                assert!(matches!(decoded, Geometry::Block));
            } else {
                let Geometry::Pieces(p) = decoded else { panic!("expected Pieces for fid={fid}") };
                assert_eq!(p.fidelity, fid);
                assert!(!p.hulls.is_empty());
            }
            assert!(matches!(map.get("UnscaledVolume"), Some(Variant::Float32(v)) if *v > 0.0));
            assert!(matches!(map.get("UnscaledCofm"), Some(Variant::Vector3(_))));
            assert!(matches!(map.get("UnscaledVolInertiaDiags"), Some(Variant::Vector3(_))));
            assert!(matches!(map.get("UnscaledVolInertiaOffDiags"), Some(Variant::Vector3(_))));
        }

        // Uncached remote mesh: Box still succeeds; Hull skips PhysicalConfigData gracefully.
        let uncached = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("Uncached")
                .with_property("MeshId", Variant::ContentId("rbxassetid://999999999991".into()))
                .with_property("InitialSize", Variant::Vector3(Vector3::new(2.0, 2.0, 2.0))),
        );
        let changes_box = super::collision_fidelity_prop_changes(&doc, &[uncached], Enum::from_u32(FIDELITY_BOX));
        assert!(changes_box.iter().any(|(_, k, _)| k.as_str() == "PhysicalConfigData"));
        let changes_hull = super::collision_fidelity_prop_changes(&doc, &[uncached], Enum::from_u32(FIDELITY_HULL));
        assert_eq!(changes_hull.len(), 1);
        assert_eq!(changes_hull[0].1.as_str(), "CollisionFidelity");
    }

    #[test]
    fn number_sequence_variant_eq_formatting_and_parsing() {
        use rbx_dom_weak::types::{NumberSequence, NumberSequenceKeypoint, Variant};
        let doc = rustudio_core::doc::Document::new_place();
        let seq = |kps: &[(f32, f32, f32)]| {
            Variant::NumberSequence(NumberSequence {
                keypoints: kps.iter().map(|&(t, v, e)| NumberSequenceKeypoint::new(t, v, e)).collect(),
            })
        };

        // Epsilon comparison in variant_eq.
        let a = seq(&[(0.0, 1.0, 0.2), (1.0, 2.0, 0.0)]);
        let b = seq(&[(0.0, 1.0 + 1e-6, 0.2 - 1e-6), (1.0, 2.0 + 1e-6, 0.0)]);
        let diff_val = seq(&[(0.0, 1.01, 0.2), (1.0, 2.0, 0.0)]);
        let diff_env = seq(&[(0.0, 1.0, 0.25), (1.0, 2.0, 0.0)]);
        let diff_len = seq(&[(0.0, 1.0, 0.2), (0.5, 1.5, 0.0), (1.0, 2.0, 0.0)]);
        assert!(super::variant_eq(&a, &b));
        assert!(!super::variant_eq(&a, &diff_val));
        assert!(!super::variant_eq(&a, &diff_env));
        assert!(!super::variant_eq(&a, &diff_len));

        // Formatting: constant 2-point zero-envelope -> number; envelope or ramp or 3+ -> "<NumberSequence>".
        assert_eq!(super::value_text(&doc, &seq(&[(0.0, 0.25, 0.0), (1.0, 0.25, 0.0)])), "0.25");
        assert_eq!(super::value_text(&doc, &seq(&[(0.0, 0.25, 0.1), (1.0, 0.25, 0.0)])), "<NumberSequence>");
        assert_eq!(super::value_text(&doc, &seq(&[(0.0, 0.0, 0.0), (1.0, 1.0, 0.0)])), "<NumberSequence>");
        assert_eq!(
            super::value_text(&doc, &seq(&[(0.0, 1.0, 0.0), (0.5, 1.0, 0.0), (1.0, 1.0, 0.0)])),
            "<NumberSequence>"
        );

        // Parsing: 1 number -> constant; 2 numbers -> linear ramp; invalid / NaN / 3+ -> None.
        let ns_old = seq(&[]);
        assert_eq!(super::parse_like(&ns_old, "2.5"), Some(seq(&[(0.0, 2.5, 0.0), (1.0, 2.5, 0.0)])));
        assert_eq!(super::parse_like(&ns_old, "0, 1"), Some(seq(&[(0.0, 0.0, 0.0), (1.0, 1.0, 0.0)])));
        assert_eq!(super::parse_like(&ns_old, "0.2 0.8"), Some(seq(&[(0.0, 0.2, 0.0), (1.0, 0.8, 0.0)])));
        assert_eq!(super::parse_like(&ns_old, "1, 2, 3"), None);
        assert_eq!(super::parse_like(&ns_old, "NaN"), None);
        assert_eq!(super::parse_like(&ns_old, "inf"), None);
        assert_eq!(super::parse_like(&ns_old, "<NumberSequence>"), None);
    }

    #[test]
    fn enum_typeahead_prefix_timeout_and_cycling() {
        let items: Vec<(String, u32)> = [
            "Plastic",
            "SmoothPlastic",
            "Neon",
            "Wood",
            "WoodPlanks",
            "Marble",
            "Slate",
            "Concrete",
            "Grass",
            "Sand",
            "Sandstone",
        ]
        .iter()
        .enumerate()
        .map(|(i, s)| ((*s).to_string(), i as u32))
        .collect();
        let mut buf = String::new();
        let mut last = None;

        // Multi-char prefix match ("woodp" -> WoodPlanks).
        let i = super::enum_typeahead_step(&items, Some(0), &mut buf, &mut last, 10.0, "w");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Wood"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 10.2, "ood");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Wood"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 10.4, "p");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("WoodPlanks"));

        // After > 1.0 s pause, buffer resets and starts a fresh query.
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 11.6, "g");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Grass"));
        assert_eq!(buf, "g");

        // Repeated single-letter presses cycle through all 'S' items and wrap around.
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 13.0, "s");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("SmoothPlastic"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 13.3, "s");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Slate"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 13.6, "s");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Sand"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 13.9, "s");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Sandstone"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 14.2, "s");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("SmoothPlastic"));

        // Prefix disambiguation within 1s ("sa" -> Sand, "sands" -> Sandstone).
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 14.5, "a");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Sand"));
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 14.7, "nds");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Sandstone"));

        // Case-insensitive match.
        let i = super::enum_typeahead_step(&items, i, &mut buf, &mut last, 16.0, "NE");
        assert_eq!(i.map(|k| items[k].0.as_str()), Some("Neon"));
    }

    #[test]
    fn theme_color_helpers_return_finite_colors_without_recursing() {
        assert_eq!(super::row_sel(), egui::Color32::from_rgb(19, 35, 93));
        assert_eq!(super::text(), egui::Color32::from_rgb(188, 190, 200));
        assert_eq!(super::read_only(), egui::Color32::from_rgb(73, 77, 90));
        assert_eq!(super::band(), rustudio_engine::theme::defaults::PANEL_DARK);
        assert_eq!(super::box_off(), rustudio_engine::theme::defaults::PANEL_ALT);
        assert_eq!(super::dropdown_bg(false), rustudio_engine::theme::defaults::PANEL_ALT);
        assert_eq!(super::dropdown_bg(true), rustudio_engine::theme::defaults::ACTIVE_TAB);
    }

    /// Regression test: tapping a property value cell must keep `platform_output.ime`
    /// populated on the opening tap frame AND on subsequent frames even if the
    /// mobile soft keyboard shrinks the Properties drawer clip rect above the row
    /// before `scroll_to_rect` takes effect — otherwise `egui-winit` / `eframe`
    /// immediately closes the OS keyboard right after opening.
    #[test]
    fn text_cell_keeps_ime_alive_on_open_and_when_clipped_by_keyboard() {
        let mut props = super::PropertiesState::default();
        let ctx = egui::Context::default();
        let key = "Size";
        let initial = "105.562, 22.928, 104.537";
        let cell_rect = egui::Rect::from_min_size(egui::pos2(120.0, 280.0), egui::vec2(180.0, 20.0));

        // Frame 1: user taps Size near the bottom of the drawer.
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 1, &mut p, key, cell_rect, initial, false, true).is_none());
        });
        out1.textures_delta.clear();
        assert!(
            out1.platform_output.ime.is_some(),
            "IME must be requested on the opening tap frame so the keyboard stays open"
        );

        // Frame 2: soft keyboard opens and shrinks the drawer's clip rect above `cell_rect`.
        let mut out2 = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_clip_rect(egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(300.0, 180.0)));
            let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
            assert!(super::text_cell_on(&mut props, 2, &mut p, key, cell_rect, initial, false, false).is_none());
        });
        out2.textures_delta.clear();
        assert!(
            out2.platform_output.ime.is_some(),
            "IME must stay populated even when the edited row is momentarily clipped below the shrunk drawer"
        );
    }

    /// Regression test: editing a text cell (e.g. `Color`) must NOT advance the
    /// Properties layout cursor by an extra row height; otherwise the row below
    /// (`Material`) shifts down while editing and clicking it lands on `MaterialVariant`.
    #[test]
    fn editing_text_cell_does_not_shift_rows_below() {
        let mut props = super::PropertiesState::default();
        let ctx = egui::Context::default();

        let mut run_frame = |frame: u64, click_color: bool| -> (egui::Rect, egui::Rect, egui::Rect) {
            let mut rects = (egui::Rect::NOTHING, egui::Rect::NOTHING, egui::Rect::NOTHING);
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
                let (r_color, v_color, _) = crate::app::Editor::cells(&mut p, "Color");
                let _ = super::text_cell_on(&mut props, frame, &mut p, "Color", v_color, "163, 162, 165", false, click_color);
                let (r_mat, _, _) = crate::app::Editor::cells(&mut p, "Material");
                let (r_var, _, _) = crate::app::Editor::cells(&mut p, "MaterialVariant");
                rects = (r_color, r_mat, r_var);
            });
            out.textures_delta.clear();
            rects
        };

        let (c0, m0, v0) = run_frame(1, false);
        let (c1, m1, v1) = run_frame(2, true); // click opens Color edit
        let (c2, m2, v2) = run_frame(3, false); // active TextEdit rendered in Color row
        assert!(props.editing_active());
        assert_eq!(c0, c1);
        assert_eq!(m0, m1);
        assert_eq!(v0, v1);
        assert_eq!(c0, c2, "Color row shifted while editing");
        assert_eq!(m0, m2, "Material row shifted down while Color was being edited");
        assert_eq!(v0, v2, "MaterialVariant row shifted down while Color was being edited");
    }

    /// Regression test: while `Color` is being edited (`text_cell_on` spawns a
    /// child `Ui`), clicking `Material` below it must deliver the click to
    /// `Material`, NOT shift widget IDs and click `MaterialVariant` instead.
    #[test]
    fn clicking_material_while_editing_color_clicks_material_not_material_variant() {
        let mut props = super::PropertiesState::default();
        let ctx = egui::Context::default();

        let run_frame = |props: &mut super::PropertiesState, frame: u64, input: egui::RawInput| -> (egui::Rect, egui::Rect, bool, bool) {
            let mut color_v = egui::Rect::NOTHING;
            let mut mat_v = egui::Rect::NOTHING;
            let mut mat_clicked = false;
            let mut var_clicked = false;
            let mut out = ctx.run_ui(input, |ui| {
                ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
                let mut p = super::Painter { ui, width: 300.0, x0: 0.0 };
                let (_, v_color, resp_color) = crate::app::Editor::cells(&mut p, "Color");
                color_v = v_color;
                let clicked_color = resp_color.clicked()
                    && resp_color.interact_pointer_pos().is_some_and(|q| q.x >= v_color.min.x);
                let _ = super::text_cell_on(
                    props,
                    frame,
                    &mut p,
                    "Color",
                    v_color,
                    "163, 162, 165",
                    false,
                    clicked_color,
                );
                let (_, v_mat, resp_mat) = crate::app::Editor::cells(&mut p, "Material");
                mat_v = v_mat;
                mat_clicked = resp_mat.clicked();
                let (_, _, resp_var) = crate::app::Editor::cells(&mut p, "MaterialVariant");
                var_clicked = resp_var.clicked();
            });
            out.textures_delta.clear();
            (color_v, mat_v, mat_clicked, var_clicked)
        };

        let pointer_event = |pos: egui::Pos2, pressed: bool| {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::PointerMoved(pos));
            input.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            input
        };

        // Frame 1: initial layout.
        let (color_v, mat_v, _, _) = run_frame(&mut props, 1, egui::RawInput::default());

        // Frames 2-3: click Color value cell to enter editing.
        run_frame(&mut props, 2, pointer_event(color_v.center(), true));
        run_frame(&mut props, 3, pointer_event(color_v.center(), false));
        assert!(props.editing_active(), "clicking Color should open text editing");

        // Frame 4: render active Color TextEdit (which spawns edit_ui child).
        run_frame(&mut props, 4, egui::RawInput::default());
        assert!(props.editing_active());

        // Frames 5-6: click Material value cell while Color is being edited.
        let (_, _, mat_down, var_down) = run_frame(&mut props, 5, pointer_event(mat_v.center(), true));
        let (_, _, mat_up, var_up) = run_frame(&mut props, 6, pointer_event(mat_v.center(), false));

        assert!(!props.editing_active(), "clicking Material should close Color text editing");
        assert!(
            mat_down || mat_up,
            "clicking Material while Color was edited should click Material (got mat={}, var={})",
            mat_down || mat_up,
            var_down || var_up
        );
        assert!(
            !(var_down || var_up),
            "clicking Material while Color was edited must NOT click MaterialVariant"
        );
    }

    #[test]
    fn divider_and_elision_prevent_mid_character_property_label_clipping() {
        // Typical desktop/mobile properties width (~250px): MaterialVariant gets room
        // without starving the value column.
        let r250 = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(250.0, 22.0));
        let div250 = super::divider_x(r250);
        assert!(div250 >= 134.0, "name column should give MaterialVariant breathing room, got {div250}");
        assert!(r250.max.x - div250 >= 104.0, "value column must not be starved, got {}", r250.max.x - div250);

        // Wide panel (320px): clean 50/50 split.
        let r320 = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(320.0, 22.0));
        assert_eq!(super::divider_x(r320), 160.0);

        // Narrow panel (180px): gracefully keeps 50/50 without panicking or starving values.
        let r180 = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(180.0, 22.0));
        assert_eq!(super::divider_x(r180), 90.0);

        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let max_w_250 = div250 - super::INDENT - super::LABEL_RIGHT_PAD;
            let mv = super::layout_elided_label(
                ui,
                "MaterialVariant",
                egui::FontId::proportional(super::FONT),
                egui::Color32::WHITE,
                max_w_250,
            );
            assert!(!mv.elided, "MaterialVariant should fit cleanly at 250px (max_w={max_w_250}, size={:?})", mv.size());

            // Long ScreenGui label at narrow width cleanly elides with '…' instead of hard-clipping.
            let max_w_narrow = 82.0;
            let sac = super::layout_elided_label(
                ui,
                "SafeAreaCompatibility",
                egui::FontId::proportional(super::FONT),
                egui::Color32::WHITE,
                max_w_narrow,
            );
            assert!(sac.elided, "SafeAreaCompatibility must elide at narrow width");
            assert!(
                sac.size().x <= max_w_narrow + 1.0,
                "elided galley must fit within max_width with padding before divider: {} > {}",
                sac.size().x,
                max_w_narrow
            );
            assert!(
                sac.rows.first().is_some_and(|row| row.text().ends_with('…')),
                "elided label must end with ellipsis, got {:?}",
                sac.rows.first().map(|r| r.text())
            );
        });
        out.textures_delta.clear();
    }

    #[test]
    fn row_sel_contrast_keeps_labels_legible_in_light_and_dark_themes() {
        let light_sel = egui::Color32::from_rgb(0xcc, 0xe2, 0xff);
        let light_text = egui::Color32::from_rgb(0x1b, 0x1d, 0x22);
        let fg_light = super::contrast_fg_on(light_sel, egui::Color32::WHITE, light_text, egui::Color32::WHITE);
        assert_eq!(fg_light, light_text);
        assert!(super::contrast_ratio(fg_light, light_sel) >= 7.0);

        let dark_sel = egui::Color32::from_rgb(19, 35, 93);
        let dark_ro = egui::Color32::from_rgb(73, 77, 90);
        let fg_dark_ro = super::contrast_fg_on(dark_sel, dark_ro, egui::Color32::from_rgb(188, 190, 200), egui::Color32::WHITE);
        assert!(super::contrast_ratio(fg_dark_ro, dark_sel) >= 7.0);
    }

    #[test]
    fn folder_icon_tint_resolves_as_editable_color3() {
        assert!(
            super::has_prop("Folder", "IconTint"),
            "Folder.IconTint must be recognized via API dump fallback"
        );
        match super::typed_empty("Folder", "IconTint") {
            Some(rbx_types::Variant::Color3(c)) => {
                assert!((c.r - 1.0).abs() < 1e-5 && (c.g - 1.0).abs() < 1e-5 && (c.b - 1.0).abs() < 1e-5);
            }
            other => panic!("expected Color3 default for Folder.IconTint, got {other:?}"),
        }
    }

    #[test]
    fn fast_is_prop_mixed_and_cached_assembly_match_bruteforce() {
        use glam::Vec3;
        use rbx_dom_weak::InstanceBuilder;
        use rbx_types::Variant;
        use rustudio_core::math::rv3;

        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        let ws = ed.game.doc.workspace().unwrap();
        let mut parts = Vec::new();
        for i in 0..64 {
            let p = ed.game.doc.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_name(if i < 32 { "Same" } else { "Other" })
                    .with_property("Size", Variant::Vector3(rv3(Vec3::new(2.0, 2.0, 2.0))))
                    .with_property("Anchored", Variant::Bool(true))
                    .with_property("Transparency", Variant::Float32(if i == 63 { 0.5 } else { 0.0 })),
            );
            parts.push(p);
        }
        // Weld two parts together to exercise the linked assembly path alongside unlinked parts.
        ed.game.doc.insert(
            parts[0],
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", Variant::Ref(parts[0]))
                .with_property("Part1", Variant::Ref(parts[1]))
                .with_property("Enabled", Variant::Bool(true)),
        );

        let same_slice = &parts[..32];
        let all_slice = &parts[..];
        for name in [
            "Name",
            "ClassName",
            "Parent",
            "Anchored",
            "Transparency",
            "Size",
            "CanCollide",
            "Mass",
            "AssemblyMass",
            "AssemblyRootPart",
        ] {
            for sel in [same_slice, all_slice] {
                let first = sel[0];
                let first_cls = ed.game.doc.class_of(first).unwrap().to_string();
                let first_val = ed.prop_value(first, &first_cls, name);
                let fast = ed.is_prop_mixed(sel, first_val.as_ref(), name);
                let slow = sel[1..].iter().any(|&r| {
                    let c = ed.game.doc.class_of(r).unwrap().to_string();
                    let other = ed.prop_value(r, &c, name);
                    !super::opt_variant_eq(first_val.as_ref(), other.as_ref())
                });
                assert_eq!(fast, slow, "is_prop_mixed mismatch for `{name}` (len={})", sel.len());
            }
        }
        assert!(!ed.is_prop_mixed(same_slice, ed.prop_value(parts[0], "Part", "Name").as_ref(), "Name"));
        assert!(ed.is_prop_mixed(all_slice, ed.prop_value(parts[0], "Part", "Name").as_ref(), "Name"));
        assert!(!ed.is_prop_mixed(same_slice, ed.prop_value(parts[0], "Part", "Transparency").as_ref(), "Transparency"));
        assert!(ed.is_prop_mixed(all_slice, ed.prop_value(parts[0], "Part", "Transparency").as_ref(), "Transparency"));
    }

    #[test]
    fn position_edit_preserves_rotation_and_rejects_non_finite_values() {
        use glam::{Mat3, Vec3};
        use rbx_dom_weak::InstanceBuilder;
        use rbx_types::Variant;
        use rustudio_core::math::{rv3, Xform};

        // Non-finite numeric strings must be rejected by parser.
        assert!(super::parse_nums("NaN, 1, 2", 3).is_none());
        assert!(super::parse_nums("inf, 0, 0", 3).is_none());
        assert!(super::parse_nums("-inf", 1).is_none());
        assert!(super::parse_like(&Variant::Float32(1.0), "NaN").is_none());
        assert!(super::parse_like(&Variant::Float32(1.0), "inf").is_none());

        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = rustudio_core::doc::Document::new_place();
        let ws = ed.game.doc.workspace().unwrap();
        let orig_rot = Mat3::from_euler(glam::EulerRot::YXZ, 0.5123, 0.2789, -0.4321);
        let orig_xf = Xform { pos: Vec3::new(1.23456, 5.0, -2.5), rot: orig_rot };
        let r = ed.game.doc.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Rotated")
                .with_property("Size", Variant::Vector3(rv3(Vec3::new(4.0, 2.0, 2.0))))
                .with_property("CFrame", Variant::CFrame(orig_xf.to_cframe())),
        );
        // Position-only edit must keep `rot` bitwise identical (no Euler round-trip drift).
        ed.set_frame_multi(&[r], super::Frame::PartCFrame, Some(Vec3::new(10.0, 5.0, -2.5)), None);
        let after = match ed.game.doc.prop(r, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf),
            other => panic!("missing CFrame: {other:?}"),
        };
        assert_eq!(after.pos, Vec3::new(10.0, 5.0, -2.5));
        assert_eq!(after.rot, orig_rot, "position-only edit drifted rotation matrix");

        // Size edit must clamp components to >= MIN_PART_SIZE (0.001).
        ed.apply_prop_edits(
            &[r],
            r,
            vec![super::Edit::Prop("Size".into(), Variant::Vector3(rv3(Vec3::new(0.0, -5.0, 0.0001))))],
        );
        let sz = match ed.game.doc.prop(r, "Size") {
            Some(Variant::Vector3(v)) => rustudio_core::math::v3(v),
            other => panic!("missing Size: {other:?}"),
        };
        assert!(
            sz.x >= rustudio_core::mech::MIN_PART_SIZE
                && sz.y >= rustudio_core::mech::MIN_PART_SIZE
                && sz.z >= rustudio_core::mech::MIN_PART_SIZE,
            "Size was not clamped to MIN_PART_SIZE: {sz:?}"
        );
    }
}
