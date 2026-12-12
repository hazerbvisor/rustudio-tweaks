//! Explorer: the instance tree, as Studio's (checks/ui/studio/explorer-*.png):
//! siblings in Studio's order (ReflectionMetadata ExplorerOrder, then name),
//! selection with Ctrl / Shift-click and the arrow keys, rename (F2), drag
//! and drop with an above / into / below indicator (several objects at once,
//! auto-scroll at the edges, auto-expand on hover), a "+" on the hovered row
//! that opens Insert Object for that object, and Studio's context menu.

mod query;
mod search;

use std::collections::HashSet;
use rustudio_core::time::Instant;

use egui::{Color32, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rbx_dom_weak::types::Ref;

use crate::app::Editor;
use rustudio_core::doc::{DocKind, Document};
use crate::icons;
use rustudio_engine::theme;

const ROW_H: f32 = 20.0;
const TOUCH_DESKTOP_ROW_H: f32 = 26.0;
const MOBILE_ROW_H: f32 = 34.0;
const INDENT: f32 = 14.0;

#[inline]
fn explorer_row_h() -> f32 {
    if rustudio_core::rustudio_settings::mobile_ui() {
        MOBILE_ROW_H
    } else if rustudio_core::rustudio_settings::touch_device() {
        TOUCH_DESKTOP_ROW_H
    } else {
        ROW_H
    }
}
/// Hovering a collapsed row this long while dragging expands it.
const AUTO_EXPAND_S: f32 = 0.6;

fn relative_luminance(c: Color32) -> f32 {
    let lin = |ch: u8| {
        let s = ch as f32 / 255.0;
        if s <= 0.039_28 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn contrast_fg_pair(bg: Color32, preferred: Color32, fallback: Color32) -> Color32 {
    if contrast_ratio(preferred, bg) >= contrast_ratio(fallback, bg) {
        preferred
    } else {
        fallback
    }
}

/// High-contrast foreground for text/icons drawn over `bg` (e.g. `theme::select_bg()`
/// or `theme::active_tab()`). Picks whichever of `theme::selection_text()` and
/// `theme::text()` has higher WCAG contrast so pale light-theme selection fills
/// (like `#cce2ff`) render crisp dark text instead of illegible white.
#[inline]
fn contrast_fg(bg: Color32) -> Color32 {
    contrast_fg_pair(bg, theme::selection_text(), theme::text())
}

fn selection_dim_fg_for(bg: Color32, preferred: Color32, fallback: Color32, dim: Color32) -> Color32 {
    if contrast_ratio(dim, bg) >= 4.5 {
        dim
    } else {
        let fg = contrast_fg_pair(bg, preferred, fallback);
        Color32::from_rgb(
            (fg.r() as f32 * 0.78 + bg.r() as f32 * 0.22).round() as u8,
            (fg.g() as f32 * 0.78 + bg.g() as f32 * 0.22).round() as u8,
            (fg.b() as f32 * 0.78 + bg.b() as f32 * 0.22).round() as u8,
        )
    }
}

/// Secondary/muted foreground on a selection fill (caret arrows, hidden-GUI rows,
/// empty-name placeholders) guaranteed to stay legible on both light and dark fills.
#[inline]
fn selection_dim_fg(bg: Color32) -> Color32 {
    selection_dim_fg_for(bg, theme::selection_text(), theme::text(), theme::text_dim())
}

/// Subtle translucent surface for action chips / addon badges drawn on `bg`.
#[inline]
fn selection_chip_bg(bg: Color32, alpha: u8) -> Color32 {
    if relative_luminance(bg) > 0.35 {
        Color32::from_rgba_unmultiplied(15, 23, 42, alpha)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, alpha)
    }
}
/// Dragging within this many points of the list's top or bottom scrolls it.
const AUTO_SCROLL_EDGE: f32 = 24.0;

#[derive(Clone)]
struct DragSelect {
    start_idx: usize,
    last_idx: usize,
    selecting: bool,
    base_selection: Vec<Ref>,
    origin: Pos2,
    active: bool,
}

#[derive(Default)]
pub struct ExplorerState {
    pub expanded: HashSet<Ref>,
    pub renaming: Option<(Ref, String)>,
    /// Select the entire name on the first frame the rename TextEdit is drawn.
    rename_select_all: bool,
    /// Frames after starting a rename during which focus-loss/outside-press
    /// checks are suppressed so touch buttons don't immediately commit/cancel.
    rename_grace: u8,
    /// Touch multi-select mode (mobile Explorer header toggle): tapping toggles
    /// rows and dragging in the left third drag-selects without scrolling.
    pub multi_select: bool,
    drag_select: Option<DragSelect>,
    /// Touch long-press tracking on an Explorer row: `(row, started, origin, fired)`.
    long_press: Option<(Ref, Instant, Pos2, bool)>,
    /// Suppresses the finger-lift click on the row that just opened its context menu
    /// via touch long-press so lifting the finger doesn't immediately dismiss it.
    suppress_click: Option<Ref>,
    pub filter: String,
    search: search::SearchState,
    pub scroll_to: Option<Ref>,
    anchor: Option<Ref>,
    /// Scroll offset and visible height from the last frame.
    offset: f32,
    view_h: f32,
    /// Rows fully inside the visible area last frame (the self-test reads it).
    pub visible: Vec<Ref>,
    /// Row rects on screen last frame and their "+" buttons (the self-test).
    pub row_rects: Vec<(Ref, Rect)>,
    pub plus_rect: Option<(Ref, Rect)>,
    /// Touch drag-handle rects on screen last frame so `ScrollArea` yields
    /// vertical drags when the user grabs the grip to reparent an object.
    grip_rects: Vec<(Ref, Rect)>,
    /// The Explorer has the keyboard (last click was in it): arrows move the selection.
    pub focused: bool,
    /// Drag hover: the row and when the pointer arrived (auto-expand).
    drag_hover: Option<(Ref, Instant)>,
    /// Flattened rows and what they were built from (doc id, tree revision,
    /// expanded-set fingerprint, filter).
    rows_cache: Option<((u64, u64, u64, String), std::rc::Rc<Vec<(Ref, usize)>>)>,
    /// While searching: ancestors of a match, drawn open (caret down).
    forced_open: HashSet<Ref>,
    /// Direct hits only, excluding ancestors shown for context.
    pub(super) matches: HashSet<Ref>,
    /// The search text last frame (clearing it reveals the selection).
    last_filter: String,
}

impl ExplorerState {
    /// True when an active touch drag-select or a touch press on an Explorer
    /// 4-dot drag grip owns `pos` so `TouchScroll` must not hijack the gesture.
    pub fn touch_drag_owns(&self, pos: Pos2) -> bool {
        self.drag_select.is_some()
            || self
                .grip_rects
                .iter()
                .any(|(_, r)| r.expand(6.0).contains(pos))
    }
}

/// Order-independent fingerprint of the expanded set.
pub(crate) fn expanded_key(st: &ExplorerState) -> u64 {
    use std::hash::{Hash, Hasher};
    st.expanded.iter().fold(st.expanded.len() as u64, |acc, r| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        r.hash(&mut h);
        acc ^ h.finish()
    })
}

/// Drag payload: the instances being dragged.
#[derive(Clone)]
pub struct DragRefs(pub Vec<Ref>);

/// An Explorer drag of instances is under way (also on the frame it is let
/// go; egui drops the payload on Escape). Plugin widgets hear it as a
/// PluginDrag* drag (plugin_host/widgets_ui.rs `explorer_drag_widget`).
pub fn explorer_drag_active(ctx: &egui::Context) -> bool {
    egui::DragAndDrop::has_payload_of_type::<DragRefs>(ctx)
}

/// The instances currently being dragged from Explorer, if any.
pub fn explorer_drag_refs(ctx: &egui::Context) -> Option<Vec<Ref>> {
    egui::DragAndDrop::payload::<DragRefs>(ctx).map(|p| p.0.clone())
}

/// Where a drop lands relative to the row under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drop {
    Above,
    Into,
    Below,
}

impl ExplorerState {
    /// Studio opens a place with every service collapsed (Workspace too);
    /// a model file shows its contents.
    pub fn expand_defaults(&mut self, doc: &Document) {
        if doc.kind == DocKind::Model {
            self.expanded.insert(doc.dom.root_ref());
        }
    }

    /// Expands every collapsed ancestor of `r`.
    pub fn expand_ancestors(&mut self, doc: &Document, r: Ref) {
        let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
        while let Some(p) = cur {
            if p.is_none() {
                break;
            }
            self.expanded.insert(p);
            cur = doc.dom.get_by_ref(p).map(|i| i.parent());
        }
    }

    /// Starts an inline rename of `r`, expanding its ancestors, scrolling it
    /// into view, and marking the rename field to focus + select all text.
    pub fn start_rename(&mut self, doc: &Document, r: Ref) -> bool {
        let Some(name) = doc.dom.get_by_ref(r).map(|i| i.name.clone()) else {
            return false;
        };
        self.expand_ancestors(doc, r);
        self.renaming = Some((r, name));
        self.rename_select_all = true;
        self.rename_grace = if rustudio_core::rustudio_settings::mobile_ui() { 8 } else { 2 };
        self.scroll_to = Some(r);
        true
    }
}

enum RenameOutcome {
    Editing,
    Cancelled,
    Committed(String),
}

fn explorer_rename_edit(state: &mut ExplorerState, ui: &mut egui::Ui, r: Ref, edit_rect: Rect) -> RenameOutcome {
    let edit_id = egui::Id::new(("explorer_rename_edit", r));
    let mut text = state.renaming.as_ref().map(|(_, t)| t.clone()).unwrap_or_default();
    if state.rename_select_all {
        ui.ctx().memory_mut(|m| m.request_focus(edit_id));
        let mut st = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(text.chars().count()),
        )));
        st.store(ui.ctx(), edit_id);
        state.rename_select_all = false;
    }
    let edit = ui.put(
        edit_rect,
        egui::TextEdit::singleline(&mut text)
            .id(edit_id)
            .margin(Vec2::new(2.0, 0.0)),
    );
    let grace = state.rename_grace > 0;
    if grace {
        state.rename_grace -= 1;
    }
    // A press anywhere else (the 3D view included, which egui's focus
    // never sees) ends the rename and keeps the new name, as in Studio.
    let clicked_out = !grace
        && ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !edit_rect.contains(p))
        });
    if grace || edit.clicked() {
        edit.request_focus();
    }
    if edit.clicked() {
        crate::android_bridge::show_keyboard_now();
    }
    let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
    if esc {
        state.renaming = None;
        state.rename_select_all = false;
        ui.ctx().memory_mut(|m| m.surrender_focus(edit_id));
        RenameOutcome::Cancelled
    } else if enter || (!grace && (edit.lost_focus() || clicked_out)) {
        state.rename_select_all = false;
        RenameOutcome::Committed(text)
    } else {
        state.renaming = Some((r, text));
        RenameOutcome::Editing
    }
}

fn has_visible_children(doc: &Document, inst: &rbx_dom_weak::Instance) -> bool {
    inst.children().iter().any(|&r| {
        doc.class_of(r).is_some_and(|c| rustudio_core::doc::editor_visible(c.as_str()))
    })
}

/// Studio's sibling order: ReflectionMetadata ExplorerOrder (an int on
/// ReflectionMetadataClass, category "Reflection", registered by
///), then the name A–Z (measured in an offline Studio).
fn sorted_children(doc: &Document, r: Ref) -> Vec<Ref> {
    let Some(inst) = doc.dom.get_by_ref(r) else {
        return Vec::new();
    };
    // DataModel children: only the services Studio's Explorer lists
    // (crate::service_visibility); the rest stay in the DataModel.
    let listed: Option<HashSet<Ref>> = (r == doc.dom.root_ref()).then(|| {
        crate::service_visibility::listed_root_children(doc, crate::service_visibility::Prefs::current())
            .into_iter()
            .collect()
    });
    let mut kids: Vec<(i32, String, Ref)> = inst
        .children()
        .iter()
        .filter(|c| listed.as_ref().is_none_or(|l| l.contains(c)))
        .filter_map(|c| doc.dom.get_by_ref(*c))
        .filter(|i| rustudio_core::doc::editor_visible(i.class.as_str()))
        .map(|i| (crate::studio_panels::explorer_order(i.class.as_str()), i.name.to_lowercase(), i.referent()))
        .collect();
    kids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    kids.into_iter().map(|(_, _, r)| r).collect()
}

/// Rows under `r` as the user expanded them.
fn flatten_open(doc: &Document, st: &ExplorerState, r: Ref, depth: usize, rows: &mut Vec<(Ref, usize)>) {
    let mut stack: Vec<(Ref, usize)> = sorted_children(doc, r).into_iter().rev().map(|r| (r, depth)).collect();
    while let Some((r, depth)) = stack.pop() {
        rows.push((r, depth));
        if st.expanded.contains(&r) {
            for c in sorted_children(doc, r).into_iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }
}

/// The rows to draw, and (while searching) the ancestors drawn open.
/// Searching keeps the tree: every match shows under its whole parent
/// chain, like Studio's filtered Explorer.
fn flatten(doc: &Document, st: &ExplorerState) -> (Vec<(Ref, usize)>, HashSet<Ref>, HashSet<Ref>) {
    let mut rows = Vec::new();
    let root = doc.dom.root_ref();
    let filter = st.filter.trim();
    if filter.is_empty() {
        flatten_open(doc, st, root, 0, &mut rows);
        return (rows, HashSet::new(), HashSet::new());
    }
    let mut matches = HashSet::new();
    let Some(query) = query::Query::parse(filter) else {
        return (rows, HashSet::new(), matches);
    };
    let mut ancestors: HashSet<Ref> = HashSet::new();
    // Search only the branches Explorer can display. The DOM also holds
    // plugin internals and transient selection adornments under hidden services.
    let mut pending = sorted_children(doc, root);
    while let Some(r) = pending.pop() {
        let Some(inst) = doc.dom.get_by_ref(r) else { continue };
        if !rustudio_core::doc::editor_visible(inst.class.as_str()) {
            continue;
        }
        pending.extend_from_slice(inst.children());
        if !query.matches(doc, inst) {
            continue;
        }
        matches.insert(r);
        let mut p = inst.parent();
        while p.is_some() && p != root && ancestors.insert(p) {
            p = doc.dom.get_by_ref(p).map(|i| i.parent()).unwrap_or_else(Ref::none);
        }
    }
    fn walk(
        doc: &Document,
        st: &ExplorerState,
        show: &HashSet<Ref>,
        ancestors: &HashSet<Ref>,
        r: Ref,
        depth: usize,
        rows: &mut Vec<(Ref, usize)>,
    ) {
        for c in sorted_children(doc, r) {
            if !show.contains(&c) && !ancestors.contains(&c) {
                continue;
            }
            rows.push((c, depth));
            if ancestors.contains(&c) {
                walk(doc, st, show, ancestors, c, depth + 1, rows);
            } else if st.expanded.contains(&c) {
                // A match the user opened shows all it holds.
                flatten_open(doc, st, c, depth + 1, &mut *rows);
            }
        }
    }
    walk(doc, st, &matches, &ancestors, root, 0, &mut rows);
    (rows, ancestors, matches)
}

impl Editor {
    pub fn explorer_ui(&mut self, ui: &mut egui::Ui) {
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
        self.explorer_ui_inner(ui);
        if let Some(idx) = inspected {
            if let Some(p) = self.game.play.as_mut() {
                if idx < p.client_windows.len() {
                    std::mem::swap(&mut self.game.doc, &mut p.client_windows[idx].doc);
                }
            }
        }
    }

    fn explorer_ui_inner(&mut self, ui: &mut egui::Ui) {
        let _p = rustudio_core::bench::scope("explorer_build");
        // The keyboard belongs to the Explorer after a click in it.
        let panel = ui.max_rect();
        if let Some(p) = ui.input(|i| if i.pointer.any_pressed() { i.pointer.press_origin() } else { None }) {
            self.explorer.focused = panel.contains(p);
        }
        // During Play: which DataModel to inspect.
        if let Some((showing, client_count, viewed_client, multi_client, multi_window, inspected_client, client_names)) = self
            .game
            .play
            .as_ref()
            .filter(|p| p.mode == rustudio_engine::runtime::RunMode::Play)
            .map(|p| {
                (
                    p.showing,
                    p.client_count,
                    p.viewed_client,
                    p.multi_client,
                    p.multi_window,
                    p.inspected_client,
                    p.client_names.clone(),
                )
            })
        {
            use rustudio_engine::runtime::Side;
            if multi_window || multi_client || client_count > 1 {
                let selected_label = if multi_window {
                    match inspected_client.filter(|&i| i < client_count) {
                        Some(idx) => client_names
                            .get(idx)
                            .cloned()
                            .unwrap_or_else(|| format!("Player{}", idx + 1)),
                        None => "Server".to_string(),
                    }
                } else if showing == Side::Server {
                    "Server".to_string()
                } else {
                    client_names
                        .get(viewed_client)
                        .cloned()
                        .unwrap_or_else(|| format!("Player{}", viewed_client + 1))
                };
                let mut pick_server = false;
                let mut pick_client: Option<usize> = None;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("View").small().color(theme::text_dim()));
                    let r = egui::ComboBox::from_id_salt("explorer_play_view_picker")
                        .width(108.0)
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            let is_srv = if multi_window {
                                inspected_client.is_none()
                            } else {
                                showing == Side::Server
                            };
                            if ui
                                .selectable_label(is_srv, "Server")
                                .on_hover_text("The server's DataModel: Scripts, ServerStorage, physics")
                                .clicked()
                                && !is_srv
                            {
                                pick_server = true;
                            }
                            for idx in 0..client_count {
                                let label = client_names
                                    .get(idx)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Player{}", idx + 1));
                                let active = if multi_window {
                                    inspected_client == Some(idx)
                                } else {
                                    showing == Side::Client && viewed_client == idx
                                };
                                if ui
                                    .selectable_label(active, &label)
                                    .on_hover_text(format!("{label}'s client DataModel"))
                                    .clicked()
                                    && !active
                                {
                                    pick_client = Some(idx);
                                }
                            }
                        })
                        .response;
                    self.ui_rects.insert("view.server", r.rect);
                    self.ui_rects.insert("view.client", r.rect);
                });
                if pick_server {
                    if multi_window {
                        if let Some(p) = self.game.play.as_mut() {
                            p.inspected_client = None;
                        }
                    } else {
                        self.show_play_side(Side::Server);
                    }
                } else if let Some(idx) = pick_client {
                    if multi_window {
                        if let Some(p) = self.game.play.as_mut() {
                            p.inspected_client = Some(idx);
                        }
                    } else {
                        self.show_play_client(idx);
                    }
                }
            } else {
                let mut pick = showing;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("View").small().color(theme::text_dim()));
                    let r = ui
                        .selectable_value(&mut pick, Side::Server, "Server")
                        .on_hover_text("The server's DataModel: Scripts, ServerStorage, physics");
                    self.ui_rects.insert("view.server", r.rect);
                    let r = ui
                        .selectable_value(&mut pick, Side::Client, "Client")
                        .on_hover_text("The client's DataModel: what replicated, plus LocalScript changes");
                    self.ui_rects.insert("view.client", r.rect);
                });
                if pick != showing {
                    self.show_play_side(pick);
                }
            }
        }
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let touch_multi = !mobile
            && (cfg!(any(target_os = "ios", target_os = "android"))
                || rustudio_core::rustudio_settings::touch_device());
        if mobile && self.explorer.renaming.is_some() {
            // Pin the rename box at the top of Explorer on mobile so shrinking
            // the drawer above Android's soft keyboard never scrolls or unmounts
            // the row being renamed out of view.
            let (rr, mut text) = self.explorer.renaming.clone().unwrap();
            let class = self
                .game
                .doc
                .dom
                .get_by_ref(rr)
                .map(|i| i.class.to_string())
                .unwrap_or_default();
            let mut commit = false;
            let mut cancel = false;
            let mut bar_rect = Rect::NOTHING;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                icons::paint_class_icon(ui.painter(), ir, &class);
                let edit_w = (ui.available_width() - 56.0).max(80.0);
                let edit_id = egui::Id::new(("explorer_mob_rename_edit", rr));
                if self.explorer.rename_select_all {
                    ui.ctx().memory_mut(|m| m.request_focus(edit_id));
                    let mut st = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).unwrap_or_default();
                    st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(text.chars().count()),
                    )));
                    st.store(ui.ctx(), edit_id);
                    self.explorer.rename_select_all = false;
                }
                let edit = ui.add_sized(
                    [edit_w, 26.0],
                    egui::TextEdit::singleline(&mut text)
                        .id(edit_id)
                        .hint_text("Rename…"),
                );
                let (ok_r, ok_resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                ui.painter().rect_filled(ok_r, 5.0, theme::accent());
                rustudio_engine::ti::paint(ui.painter(), ok_r.shrink(4.0), "check", theme::text_on(theme::accent()));
                let (no_r, no_resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                ui.painter().rect_filled(no_r, 5.0, theme::panel_alt());
                rustudio_engine::ti::paint(ui.painter(), no_r.shrink(4.0), "x", theme::text());

                bar_rect = edit.rect.union(ok_r).union(no_r);
                let grace = self.explorer.rename_grace > 0;
                if grace {
                    self.explorer.rename_grace -= 1;
                }
                if grace || edit.clicked() {
                    edit.request_focus();
                }
                if edit.clicked() {
                    crate::android_bridge::show_keyboard_now();
                }
                if ok_resp.clicked() {
                    commit = true;
                } else if no_resp.clicked() {
                    cancel = true;
                } else {
                    let (enter, esc) =
                        ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
                    let clicked_out = !grace
                        && ui.input(|i| {
                            i.pointer.any_pressed()
                                && i.pointer.interact_pos().is_some_and(|p| !bar_rect.contains(p))
                        });
                    if esc {
                        cancel = true;
                    } else if enter || (!grace && (edit.lost_focus() || clicked_out)) {
                        commit = true;
                    }
                }
            });
            if cancel {
                self.explorer.renaming = None;
                self.explorer.rename_select_all = false;
                ui.ctx().memory_mut(|m| m.surrender_focus(egui::Id::new(("explorer_mob_rename_edit", rr))));
                crate::android_bridge::hide_keyboard_now();
            } else if commit {
                self.explorer.renaming = None;
                self.explorer.rename_select_all = false;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    self.game.doc.rename(rr, trimmed);
                }
                crate::android_bridge::hide_keyboard_now();
            } else {
                self.explorer.renaming = Some((rr, text));
            }
        } else if !mobile && !touch_multi {
            self.explorer_search(ui);
        } else {
            ui.horizontal(|ui| {
                let search_w = if touch_multi {
                    (ui.available_width() - 28.0).max(60.0)
                } else {
                    f32::INFINITY
                };
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.explorer.filter)
                        .id(egui::Id::new("explorer_filter"))
                        .hint_text("Search")
                        .desired_width(search_w),
                );
                self.ui_rects.insert("explorer.search", r.rect);
                // An "x" inside the box's right end clears the search.
                if !self.explorer.filter.is_empty() {
                    let x_rect = Rect::from_center_size(
                        Pos2::new(r.rect.max.x - 10.0, r.rect.center().y),
                        Vec2::splat(14.0),
                    );
                    let x = ui.interact(x_rect, egui::Id::new("explorer_search_clear"), Sense::click());
                    let x = x.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text("Clear search");
                    let col = if x.hovered() { theme::text() } else { theme::text_dim() };
                    rustudio_engine::ti::paint(ui.painter(), x_rect, "x", col);
                    self.ui_rects.insert("explorer.search_clear", x_rect);
                    if x.clicked() {
                        self.explorer.filter.clear();
                    }
                }
                if touch_multi {
                    let (mr, mresp) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::click());
                    let active = self.explorer.multi_select;
                    let bg = if active {
                        theme::accent()
                    } else if mresp.hovered() {
                        theme::panel_alt()
                    } else {
                        Color32::TRANSPARENT
                    };
                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(mr, 4.0, bg);
                    }
                    let ic = if active { theme::text_on(theme::accent()) } else { theme::text() };
                    rustudio_engine::ti::paint(ui.painter(), mr.shrink(3.0), "list-check", ic);
                    let tip = if active {
                        "Multi-Select (On — tap rows or viewport parts to toggle)"
                    } else {
                        "Multi-Select (Off)"
                    };
                    let mresp = mresp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(tip);
                    if mresp.clicked() {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        self.explorer.multi_select = !self.explorer.multi_select;
                    }
                }
            });
        }
        // Clearing the search keeps what was picked in it in view.
        if rustudio_core::rustudio_settings::explorer_expand_selection()
            && self.explorer.filter.trim().is_empty() && !self.explorer.last_filter.trim().is_empty() {
            let sel = self.game.doc.selection.clone();
            for &s in &sel {
                self.explorer.expand_ancestors(&self.game.doc, s);
            }
            if let Some(&last) = sel.last() {
                self.explorer.scroll_to = Some(last);
            }
        }
        if self.explorer.last_filter != self.explorer.filter {
            self.explorer.last_filter = self.explorer.filter.clone();
        }
        ui.add_space(2.0);
        let key = (
            self.game.doc.id,
            if self.explorer.filter.contains(['=', '<', '>', ':']) {
                self.game.doc.revision
            } else {
                self.game.doc.tree_revision
            },
            expanded_key(&self.explorer),
            self.explorer.filter.clone(),
        );
        let rows = match &self.explorer.rows_cache {
            Some((k, rows)) if *k == key => rows.clone(),
            _ => {
                let _p = rustudio_core::bench::scope("explorer_rebuild");
                let (rows, forced, matches) = flatten(&self.game.doc, &self.explorer);
                self.explorer.matches = matches;
                let rows = std::rc::Rc::new(rows);
                self.explorer.forced_open = forced;
                self.explorer.rows_cache = Some((key, rows.clone()));
                rows
            }
        };
        if !mobile && !touch_multi {
            self.explorer_search_results(ui, &rows);
        }
        if self.explorer.focused
            && self.explorer.renaming.is_none()
            && !ui.ctx().egui_wants_keyboard_input()
            && !self.plugin_ui.has_text_focus()
        {
            self.explorer_keys(ui, &rows);
        }
        // show_rows spaces rows by row height + item spacing: zero the
        // spacing so row i sits exactly at i * ROW_H.
        ui.spacing_mut().item_spacing.y = 0.0;
        let dragging = egui::DragAndDrop::has_payload_of_type::<DragRefs>(ui.ctx());
        let list_rect = ui.available_rect_before_wrap();
        let left_third_x = list_rect.min.x + list_rect.width() / 3.0;
        let multi_on = (mobile || touch_multi) && self.explorer.multi_select && self.explorer.renaming.is_none();
        let (ptr_down, ptr_released, ptr_origin, ptr_pos) = ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.any_released() || i.pointer.any_click(),
                i.pointer.press_origin(),
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            )
        });
        if !multi_on || dragging {
            self.explorer.drag_select = None;
        }
        if !ptr_down || dragging || self.explorer.renaming.is_some() || self.explorer.drag_select.is_some() {
            self.explorer.long_press = None;
        }
        if !ptr_down && !ptr_released {
            self.explorer.suppress_click = None;
        }
        let pointer_in_left_third = multi_on
            && !dragging
            && ptr_down
            && ptr_origin.is_some_and(|o| {
                list_rect.contains(o)
                    && o.x <= left_third_x
                    && ui.ctx().layer_id_at(o) == Some(ui.layer_id())
            });
        let touch_dev = mobile || rustudio_core::rustudio_settings::touch_device();
        let pointer_on_grip = touch_dev
            && ptr_down
            && ptr_origin.is_some_and(|o| {
                self.explorer.grip_rects.iter().any(|(_, r)| r.expand(4.0).contains(o))
                    && ui.ctx().layer_id_at(o) == Some(ui.layer_id())
            });
        let mut scroll = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("explorer_scroll");
        if pointer_in_left_third || self.explorer.drag_select.is_some() || pointer_on_grip || dragging {
            scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
                scroll_bar: true,
                drag: egui::scroll_area::DragScroll::Never,
                mouse_wheel: true,
            });
        }
        self.explorer.grip_rects.clear();
        let row_h = explorer_row_h();
        if let Some(target) = self.explorer.scroll_to.take() {
            if let Some(idx) = rows.iter().position(|(r, _)| *r == target) {
                let view_h = if self.explorer.view_h > 0.0 { self.explorer.view_h } else { ui.available_height() };
                let cur = self.explorer.offset;
                let y = idx as f32 * row_h;
                if y < cur || y + row_h > cur + view_h {
                    scroll = scroll.vertical_scroll_offset((y - view_h * 0.4).max(0.0));
                }
            }
        }
        let mut actions: Vec<RowAction> = Vec::new();
        let mut drawn: Vec<(Ref, Rect)> = Vec::new();
        self.explorer.plus_rect = None;
        let out = scroll.show_rows(ui, row_h, rows.len(), |ui, range| {
            // Dragging near the top or bottom edge scrolls the list.
            if dragging {
                let clip = ui.clip_rect();
                if let Some(p) = ui.ctx().pointer_hover_pos().or_else(|| ui.ctx().pointer_interact_pos()) {
                    if clip.x_range().contains(p.x) {
                        if p.y < clip.min.y + AUTO_SCROLL_EDGE && p.y > clip.min.y - AUTO_SCROLL_EDGE {
                            ui.scroll_with_delta(Vec2::new(0.0, 6.0));
                        } else if p.y > clip.max.y - AUTO_SCROLL_EDGE && p.y < clip.max.y + AUTO_SCROLL_EDGE {
                            ui.scroll_with_delta(Vec2::new(0.0, -6.0));
                        }
                    }
                }
            }
            for i in range {
                let (r, depth) = rows[i];
                let top = ui.cursor().min.y;
                self.explorer_row(ui, r, depth, row_h, &mut actions);
                drawn.push((r, Rect::from_min_max(egui::pos2(ui.min_rect().min.x, top), egui::pos2(ui.max_rect().max.x, top + row_h))));
                self.hud.explorer_rows += 1;
            }
            // Space below the rows accepts drops onto the default parent.
            let rest = ui.available_rect_before_wrap();
            if rest.height() > 4.0 {
                let resp = ui.allocate_rect(rest, Sense::click());
                if egui::DragAndDrop::has_payload_of_type::<DragRefs>(ui.ctx()) {
                    if let Some(p) = resp.dnd_release_payload::<DragRefs>() {
                        actions.push(RowAction::Reparent(p.0.clone(), self.game.doc.default_parent()));
                    }
                }
                if resp.clicked() {
                    actions.push(RowAction::ClearSelection);
                }
            }
        });
        if dragging {
            ui.ctx().request_repaint();
            if rustudio_core::rustudio_settings::mobile_ui()
                || rustudio_core::rustudio_settings::touch_device()
            {
                if let (Some(payload), Some(pos)) = (
                    egui::DragAndDrop::payload::<DragRefs>(ui.ctx()),
                    ui.ctx().pointer_hover_pos().or_else(|| ui.ctx().pointer_interact_pos()),
                ) {
                    let badge_text = if payload.0.len() == 1 {
                        self.game
                            .doc
                            .dom
                            .get_by_ref(payload.0[0])
                            .map(|i| format!("Move {}", i.name))
                            .unwrap_or_else(|| "Move object".to_string())
                    } else {
                        format!("Move {} objects", payload.0.len())
                    };
                    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("explorer_drag_badge"));
                    let p = ui.ctx().layer_painter(layer);
                    let font = egui::FontId::proportional(12.0);
                    let fg = theme::text();
                    let galley = ui.fonts_mut(|f| f.layout_no_wrap(badge_text, font, fg));
                    let size = galley.size() + Vec2::new(14.0, 8.0);
                    let pill = Rect::from_center_size(pos - Vec2::new(0.0, 26.0), size);
                    p.rect_filled(pill, 6.0, theme::panel_dark().gamma_multiply(0.95));
                    p.rect_stroke(pill, 6.0, Stroke::new(1.0, theme::accent()), egui::StrokeKind::Inside);
                    p.galley(pill.min + Vec2::new(7.0, 4.0), galley, fg);
                }
            }
        } else {
            self.explorer.drag_hover = None;
        }
        self.explorer.offset = out.state.offset.y;
        self.explorer.view_h = out.inner_rect.height();
        let (vis_top, vis_bottom) = (out.inner_rect.min.y, out.inner_rect.max.y);

        // Mobile multi-select: left-third drag-select zone (no scrolling).
        let mut suppress_click = false;
        if multi_on && !dragging {
            let rail = Rect::from_min_max(
                out.inner_rect.min,
                Pos2::new(out.inner_rect.min.x + out.inner_rect.width() / 3.0, out.inner_rect.max.y),
            );
            let row_idx_at_y = |y: f32| -> Option<usize> {
                let target_ref = drawn
                    .iter()
                    .find(|(_, r)| y >= r.min.y && y < r.max.y)
                    .or_else(|| {
                        if let Some(first) = drawn.first() {
                            if y < first.1.min.y {
                                return Some(first);
                            }
                        }
                        if let Some(last) = drawn.last() {
                            if y >= last.1.max.y {
                                return Some(last);
                            }
                        }
                        None
                    })
                    .map(|(r, _)| *r)?;
                rows.iter().position(|(r, _)| *r == target_ref)
            };

            if ptr_down {
                if self.explorer.drag_select.is_none() {
                    if let Some(origin) = ptr_origin {
                        if rail.contains(origin) && ui.ctx().layer_id_at(origin) == Some(ui.layer_id()) {
                            if let Some(start_idx) = row_idx_at_y(origin.y) {
                                let start_ref = rows[start_idx].0;
                                let selecting = !self.game.doc.selection.contains(&start_ref);
                                self.explorer.drag_select = Some(DragSelect {
                                    start_idx,
                                    last_idx: start_idx,
                                    selecting,
                                    base_selection: self.game.doc.selection.clone(),
                                    origin,
                                    active: false,
                                });
                            }
                        }
                    }
                }
                if let (Some(ds), Some(pos)) = (self.explorer.drag_select.as_mut(), ptr_pos) {
                    let cur_idx = row_idx_at_y(pos.y).unwrap_or(ds.last_idx);
                    if !ds.active && (cur_idx != ds.start_idx || (pos - ds.origin).length() > 6.0) {
                        ds.active = true;
                    }
                    if ds.active {
                        suppress_click = true;
                        let (lo, hi) = (ds.start_idx.min(cur_idx), ds.start_idx.max(cur_idx));
                        let mut sel = ds.base_selection.clone();
                        if ds.selecting {
                            for &(r, _) in &rows[lo..=hi] {
                                if !sel.contains(&r) {
                                    sel.push(r);
                                }
                            }
                        } else {
                            let remove: HashSet<Ref> = rows[lo..=hi].iter().map(|(r, _)| *r).collect();
                            sel.retain(|r| !remove.contains(r));
                        }
                        self.game.doc.selection = sel;
                        self.explorer.anchor = Some(rows[cur_idx].0);
                        if cur_idx != ds.last_idx {
                            ds.last_idx = cur_idx;
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        }
                    }
                }
            } else if let Some(ds) = self.explorer.drag_select.take() {
                if ds.active {
                    suppress_click = true;
                }
            }

            let active = self.explorer.drag_select.as_ref().is_some_and(|ds| ds.active);
            let p = ui.painter_at(out.inner_rect);
            p.rect_filled(
                rail,
                0.0,
                Color32::from_rgba_unmultiplied(70, 145, 255, if active { 26 } else { 12 }),
            );
            p.line_segment(
                [Pos2::new(rail.max.x, rail.min.y), Pos2::new(rail.max.x, rail.max.y)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(70, 145, 255, if active { 90 } else { 42 })),
            );
        }

        self.explorer.row_rects = drawn.clone();
        self.explorer.visible = drawn
            .into_iter()
            .filter(|(_, r)| r.min.y >= vis_top - 0.5 && r.max.y <= vis_bottom + 0.5)
            .map(|(r, _)| r)
            .collect();
        for a in actions {
            if suppress_click && matches!(a, RowAction::Click(..) | RowAction::Toggle(..) | RowAction::ClearSelection) {
                continue;
            }
            self.apply_row_action(a, &rows);
        }
        if self.explorer.rename_select_all {
            ui.ctx().request_repaint();
        }
    }

    pub(crate) fn start_explorer_rename(&mut self, r: Ref) {
        if self.explorer.start_rename(&self.game.doc, r) {
            crate::android_bridge::show_keyboard_now();
        }
    }

    /// Arrow keys: Up / Down move the selection (Shift extends it), Left
    /// collapses or goes to the parent, Right expands or goes to the first child.
    fn explorer_keys(&mut self, ui: &egui::Ui, rows: &[(Ref, usize)]) {
        use egui::Key;
        let (up, down, left, right, shift) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.modifiers.shift,
            )
        });
        if !(up || down || left || right) {
            return;
        }
        let cur = self.game.doc.selection.last().copied();
        let idx = cur.and_then(|c| rows.iter().position(|(r, _)| *r == c));
        if up || down {
            let next = match idx {
                Some(i) if up => i.saturating_sub(1),
                Some(i) => (i + 1).min(rows.len().saturating_sub(1)),
                None => 0,
            };
            if let Some((r, _)) = rows.get(next) {
                let r = *r;
                if shift {
                    let anchor = self.explorer.anchor.unwrap_or(r);
                    if let (Some(a), Some(b)) = (rows.iter().position(|(x, _)| *x == anchor), Some(next)) {
                        let (lo, hi) = (a.min(b), a.max(b));
                        let mut sel: Vec<Ref> = rows[lo..=hi].iter()
                            .filter(|(x, _)| self.explorer.filter.trim().is_empty() || self.explorer.matches.contains(x))
                            .map(|(x, _)| *x).collect();
                        // (the moving end last: it is the one the next arrow moves)
                        sel.retain(|x| *x != r);
                        sel.push(r);
                        self.game.doc.selection = sel;
                    }
                } else {
                    self.game.doc.selection = vec![r];
                    self.explorer.anchor = Some(r);
                }
                self.explorer.scroll_to = Some(r);
            }
            return;
        }
        let Some(c) = cur else {
            return;
        };
        let has_kids = self.game.doc.dom.get_by_ref(c).is_some_and(|i| has_visible_children(&self.game.doc, i));
        if left {
            if self.explorer.expanded.contains(&c) {
                self.explorer.expanded.remove(&c);
            } else if let Some(p) = self.game.doc.dom.get_by_ref(c).map(|i| i.parent()) {
                if p != self.game.doc.dom.root_ref() && !p.is_none() {
                    self.game.doc.selection = vec![p];
                    self.explorer.anchor = Some(p);
                    self.explorer.scroll_to = Some(p);
                }
            }
        } else if right && has_kids {
            if !self.explorer.expanded.contains(&c) {
                self.explorer.expanded.insert(c);
            } else if let Some(first) = sorted_children(&self.game.doc, c).first() {
                self.game.doc.selection = vec![*first];
                self.explorer.anchor = Some(*first);
                self.explorer.scroll_to = Some(*first);
            }
        }
    }

    fn explorer_row(&mut self, ui: &mut egui::Ui, r: Ref, depth: usize, row_h: f32, actions: &mut Vec<RowAction>) {
        let Some(inst) = self.game.doc.dom.get_by_ref(r) else {
            return;
        };
        let name = inst.name.clone();
        let class = inst.class.to_string();
        let shape = self.game.doc.prop(r, "Shape").and_then(|v| match v {
            rbx_types::Variant::Enum(e) => Some(e.to_u32()),
            rbx_types::Variant::EnumItem(e) => Some(e.value),
            _ => None,
        });
        let parent = inst.parent();
        let has_children = has_visible_children(&self.game.doc, inst);
        let selected = self.selection_contains(r);
        let expanded = self.explorer.expanded.contains(&r) || self.explorer.forced_open.contains(&r);

        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let touch_multi = !mobile
            && (cfg!(any(target_os = "ios", target_os = "android"))
                || rustudio_core::rustudio_settings::touch_device());
        let row_sense = if mobile {
            Sense::click()
        } else {
            Sense::click_and_drag()
        };
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), row_sense);
        let painter = ui.painter_at(rect);
        // Drag over this row: above / into / below by the pointer's height.
        let drag_pos = ui.ctx().pointer_hover_pos().or_else(|| ui.ctx().pointer_interact_pos());
        let drag_over_row = egui::DragAndDrop::has_payload_of_type::<DragRefs>(ui.ctx())
            && (resp.contains_pointer() || drag_pos.is_some_and(|p| rect.contains(p)));
        let drop = drag_over_row.then(|| {
            if depth == 0 {
                return Drop::Into;
            }
            let y = drag_pos.map_or(rect.center().y, |p| p.y);
            let t = (y - rect.min.y) / rect.height();
            if t < 0.25 {
                Drop::Above
            } else if t > 0.75 && !expanded {
                Drop::Below
            } else {
                Drop::Into
            }
        });
        let sel_bg = theme::select_bg();
        let sel_fg = contrast_fg(sel_bg);
        let sel_dim_fg = selection_dim_fg(sel_bg);
        let sel_is_light = relative_luminance(sel_bg) > 0.35;
        if selected {
            painter.rect_filled(rect, 0.0, sel_bg);
        } else if resp.hovered() || drop.is_some() {
            painter.rect_filled(rect, 0.0, theme::hover_bg());
        }
        // Team Create remote collaborator selection highlight in Explorer.
        if let Some((peer_name, peer_col)) = self.live_peer_selecting(r) {
            let c32 = Color32::from_rgb(
                (peer_col[0].clamp(0.0, 1.0) * 255.0) as u8,
                (peer_col[1].clamp(0.0, 1.0) * 255.0) as u8,
                (peer_col[2].clamp(0.0, 1.0) * 255.0) as u8,
            );
            let tint = Color32::from_rgba_unmultiplied(c32.r(), c32.g(), c32.b(), 28);
            if !selected {
                painter.rect_filled(rect, 0.0, tint);
            }
            let bar = Rect::from_min_max(rect.min, Pos2::new(rect.min.x + 3.0, rect.max.y));
            painter.rect_filled(bar, 0.0, c32);
            painter.rect_stroke(rect.shrink(0.5), 1.0, Stroke::new(1.0, c32), egui::StrokeKind::Inside);
            if resp.hovered() {
                let _ = resp.clone().on_hover_text(format!("Selected by {peer_name}"));
            }
        }
        let touch_row = mobile || rustudio_core::rustudio_settings::touch_device();
        let renaming = self.explorer.renaming.as_ref().is_some_and(|(rr, _)| *rr == r);
        // Script uncommitted draft indicator dot in Explorer.
        if matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript")
            && self.live_script_has_draft(r) == Some(true)
            && !(touch_row && selected && !renaming)
        {
            let dot = Pos2::new(rect.max.x - 10.0, rect.center().y);
            painter.circle_filled(dot, 3.0, theme::accent());
        }
        let x0 = rect.min.x + 4.0 + depth as f32 * INDENT;
        match drop {
            Some(Drop::Into) => {
                painter.rect_stroke(rect.shrink(1.0), 2.0, Stroke::new(1.5, theme::accent()), egui::StrokeKind::Inside);
            }
            Some(d) => {
                let y = if d == Drop::Above { rect.min.y + 1.0 } else { rect.max.y - 1.0 };
                painter.line_segment([Pos2::new(x0, y), Pos2::new(rect.max.x - 4.0, y)], Stroke::new(2.0, theme::accent()));
                painter.circle_filled(Pos2::new(x0, y), 3.0, theme::accent());
            }
            None => {}
        }
        // Auto-expand a collapsed row the drag rests on.
        if drop.is_some() && has_children && !expanded {
            match self.explorer.drag_hover {
                Some((h, since)) if h == r => {
                    if since.elapsed().as_secs_f32() > AUTO_EXPAND_S {
                        self.explorer.expanded.insert(r);
                        self.explorer.drag_hover = None;
                    }
                }
                _ => self.explorer.drag_hover = Some((r, Instant::now())),
            }
        }
        let tri_rect = if mobile {
            Rect::from_center_size(Pos2::new(x0 + 10.0, rect.center().y), Vec2::splat(16.0))
        } else {
            Rect::from_center_size(Pos2::new(x0 + 6.0, rect.center().y), Vec2::splat(12.0))
        };
        let tri_hit_rect = if mobile {
            Rect::from_min_max(
                Pos2::new((x0 - 10.0).max(rect.min.x), rect.min.y),
                Pos2::new(x0 + 28.0, rect.max.y),
            )
        } else {
            tri_rect.expand(3.0)
        };
        if has_children {
            let glyph = if expanded { "caret-down-filled" } else { "caret-right-filled" };
            let tri_col = if selected { sel_dim_fg } else { theme::text_dim() };
            rustudio_engine::ti::paint(&painter, tri_rect, glyph, tri_col);
        }
        let is_starter_gui = class == "StarterGui";
        let sg_ref = self.game.doc.find_child(self.game.doc.dom.root_ref(), "StarterGui");
        let gui_hidden = !self.starter_gui_shown()
            && sg_ref.is_some_and(|sg| r == sg || self.game.doc.is_ancestor(sg, r));
        let icon_x = if mobile { x0 + 30.0 } else { x0 + 22.0 };
        let icon_rect = Rect::from_center_size(Pos2::new(icon_x, rect.center().y), Vec2::splat(16.0));
        icons::paint_instance_icon(&painter, icon_rect, &class, shape);
        let text_pos = Pos2::new(if mobile { x0 + 42.0 } else { x0 + 34.0 }, rect.center().y);
        // StarterGui eye toggle (ShowDevelopmentGui): toggles edit-mode UI
        // visibility on StarterGui (Studio's UI visibility toggle and the
        // Explorer's dimmed StarterGui rows).
        let eye_rect = is_starter_gui.then(|| {
            Rect::from_center_size(Pos2::new(rect.max.x - 10.0, rect.center().y), Vec2::splat(16.0))
        });
        let eye = eye_rect.map(|er| {
            let e = ui.interact(er, egui::Id::new(("explorer_gui_eye", r)), Sense::click());
            let shown = self.starter_gui_shown();
            if e.hovered() {
                painter.rect_filled(er.expand(1.0), 3.0, theme::active_tab());
            }
            let glyph = if shown { "eye" } else { "eye-off" };
            let col = if e.hovered() {
                contrast_fg(theme::active_tab())
            } else if selected {
                if shown { sel_fg } else { sel_dim_fg }
            } else if shown {
                theme::text()
            } else {
                theme::text_dim()
            };
            rustudio_engine::ti::paint(&painter, er, glyph, col);
            e.on_hover_text("Toggle UI Visibility (ShowDevelopmentGui)")
        });
        // The "+" just right of the name while the row is hovered (Studio's quick insert),
        // or right-aligned touch quick actions (+, Rename, Delete, Drag, More) on the selected row,
        // budgeted to the available width so buttons never collide with the icon or row label.
        let label = if name.is_empty() { format!("({class})") } else { name.clone() };
        let name_w = ui.fonts_mut(|f| f.layout_no_wrap(label, egui::FontId::proportional(13.0), theme::text()).size().x);
        let right_pad = if is_starter_gui { 28.0 } else { 10.0 };
        let mut mob_more = None;
        let mut mob_rename = None;
        let mut mob_delete = None;
        let mut mob_drag = None;
        let mut actions_left_x = rect.max.x - if is_starter_gui { 24.0 } else { 4.0 };
        let plus = if touch_row && selected && !renaming {
            let btn_sz = if mobile { 24.0 } else { 20.0 };
            let btn_gap = 3.0;
            let btn_step = btn_sz + btn_gap;
            let grip_sz = if mobile { Vec2::new(34.0, 32.0) } else { Vec2::new(26.0, 22.0) };
            let grip_gap = 4.0;
            let icon_inset = if mobile { 4.0 } else { 3.0 };
            let right_edge = rect.max.x - if is_starter_gui { 24.0 } else { 4.0 };
            let min_label_w = name_w.min(68.0).max(36.0);
            let label_min_end = text_pos.x + min_label_w + 6.0;
            let avail_w = (right_edge - label_min_end).max(0.0);
            let mut plan = plan_touch_row_actions(avail_w, depth, btn_sz, btn_step, grip_sz.x, grip_gap);
            if !plan.more && right_edge - btn_sz >= icon_rect.max.x + 12.0 {
                plan.more = true;
            }

            let mut right_x = right_edge;
            let action_chip_bg = selection_chip_bg(sel_bg, if sel_is_light { 24 } else { 28 });
            if plan.more {
                let mr = Rect::from_min_max(
                    Pos2::new(right_x - btn_sz, rect.center().y - btn_sz * 0.5),
                    Pos2::new(right_x, rect.center().y + btn_sz * 0.5),
                );
                right_x = mr.min.x - btn_gap;
                actions_left_x = mr.min.x - 6.0;
                let more = ui.interact(mr, egui::Id::new(("explorer_mob_more", r)), Sense::click());
                painter.rect_filled(mr, 5.0, action_chip_bg);
                rustudio_engine::ti::paint(&painter, mr.shrink(icon_inset), "dots-vertical", sel_fg);
                mob_more = Some(more);
            }
            if plan.delete {
                let dr = Rect::from_min_max(
                    Pos2::new(right_x - btn_sz, rect.center().y - btn_sz * 0.5),
                    Pos2::new(right_x, rect.center().y + btn_sz * 0.5),
                );
                right_x = dr.min.x - btn_gap;
                actions_left_x = dr.min.x - 6.0;
                let d = ui.interact(dr, egui::Id::new(("explorer_mob_del", r)), Sense::click());
                let (del_bg, del_fg) = if sel_is_light {
                    (Color32::from_rgba_unmultiplied(204, 43, 43, 32), theme::error())
                } else {
                    (Color32::from_rgba_unmultiplied(239, 68, 68, 42), Color32::from_rgb(248, 130, 130))
                };
                painter.rect_filled(dr, 5.0, del_bg);
                rustudio_engine::ti::paint(&painter, dr.shrink(icon_inset), "trash", del_fg);
                mob_delete = Some(d);
            }
            if plan.rename {
                let rr = Rect::from_min_max(
                    Pos2::new(right_x - btn_sz, rect.center().y - btn_sz * 0.5),
                    Pos2::new(right_x, rect.center().y + btn_sz * 0.5),
                );
                right_x = rr.min.x - btn_gap;
                actions_left_x = rr.min.x - 6.0;
                let ren = ui.interact(rr, egui::Id::new(("explorer_mob_rename", r)), Sense::click());
                painter.rect_filled(rr, 5.0, action_chip_bg);
                rustudio_engine::ti::paint(&painter, rr.shrink(icon_inset), "pencil", sel_fg);
                mob_rename = Some(ren);
            }
            let plus_resp = if plan.plus {
                let pr = Rect::from_min_max(
                    Pos2::new(right_x - btn_sz, rect.center().y - btn_sz * 0.5),
                    Pos2::new(right_x, rect.center().y + btn_sz * 0.5),
                );
                right_x = pr.min.x - grip_gap;
                actions_left_x = pr.min.x - 6.0;
                let p = ui.interact(pr, egui::Id::new(("explorer_plus", r)), Sense::click());
                painter.rect_filled(pr, 5.0, action_chip_bg);
                rustudio_engine::ti::paint(&painter, pr.shrink(icon_inset), "plus", sel_fg);
                self.explorer.plus_rect = Some((r, pr));
                Some(p)
            } else {
                None
            };
            if plan.drag {
                let gr = Rect::from_min_max(
                    Pos2::new(right_x - grip_sz.x, rect.center().y - grip_sz.y * 0.5),
                    Pos2::new(right_x, rect.center().y + grip_sz.y * 0.5),
                );
                actions_left_x = gr.min.x - 6.0;
                let g = ui.interact(gr, egui::Id::new(("explorer_mob_drag", r)), Sense::click_and_drag());
                let active_drag = g.dragged() || g.is_pointer_button_down_on();
                let (fill, grip_fg) = if active_drag {
                    let accent = theme::accent();
                    (accent, theme::text_on(accent))
                } else {
                    (selection_chip_bg(sel_bg, if sel_is_light { 32 } else { 42 }), sel_fg)
                };
                painter.rect_filled(gr, 6.0, fill);
                rustudio_engine::ti::paint(&painter, gr.shrink(if mobile { 5.0 } else { 3.5 }), "grip-vertical", grip_fg);
                self.explorer.grip_rects.push((r, gr));
                mob_drag = Some(g);
            }
            plus_resp
        } else if !renaming {
            let plus_x = (text_pos.x + name_w + 6.0 + 8.0).min(rect.max.x - right_pad);
            let plus_rect = Rect::from_center_size(Pos2::new(plus_x, rect.center().y), Vec2::splat(16.0));
            let row_hot = ui.rect_contains_pointer(rect) && !egui::DragAndDrop::has_any_payload(ui.ctx());
            let plus = row_hot.then(|| ui.interact(plus_rect, egui::Id::new(("explorer_plus", r)), Sense::click()));
            if let Some(p) = &plus {
                if p.hovered() {
                    painter.rect_filled(plus_rect.expand(1.0), 3.0, theme::active_tab());
                }
                let plus_col = if p.hovered() {
                    contrast_fg(theme::active_tab())
                } else if selected {
                    sel_fg
                } else {
                    theme::text()
                };
                rustudio_engine::ti::paint(&painter, plus_rect, "plus", plus_col);
                self.explorer.plus_rect = Some((r, plus_rect));
                actions_left_x = actions_left_x.min(plus_rect.min.x - 4.0);
            }
            plus
        } else {
            None
        };

        if renaming && !mobile {
            let edit_rect = Rect::from_min_max(Pos2::new(text_pos.x, rect.min.y + 1.0), Pos2::new(rect.max.x - 4.0, rect.max.y - 1.0));
            if let RenameOutcome::Committed(text) = explorer_rename_edit(&mut self.explorer, ui, r, edit_rect) {
                actions.push(RowAction::Rename(r, text));
            }
        } else {
            // Studio ExplorerPlugin (IsGuiShown + getIsIconEnabled): dim StarterGui
            // and its descendants when ShowDevelopmentGui is false.
            let color = if selected {
                if gui_hidden { sel_dim_fg } else { sel_fg }
            } else if gui_hidden {
                theme::text_dim()
            } else {
                theme::text()
            };
            let (label, col) = if name.is_empty() {
                (format!("({class})"), if selected { sel_dim_fg } else { theme::text_dim() })
            } else {
                (name.clone(), color)
            };
            let label_max_w = (actions_left_x - text_pos.x).max(0.0);
            if label_max_w > 4.0 {
                let mut job = egui::text::LayoutJob::single_section(
                    label,
                    egui::TextFormat {
                        font_id: egui::FontId::proportional(13.0),
                        color: col,
                        ..Default::default()
                    },
                );
                job.wrap = egui::text::TextWrapping {
                    max_width: label_max_w,
                    max_rows: 1,
                    break_anywhere: true,
                    overflow_character: Some('…'),
                };
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                let text_origin = Pos2::new(text_pos.x, text_pos.y - galley.size().y * 0.5);
                painter.galley(text_origin, galley, col);
            }

            // Right-aligned programmable addon row badges (Milestone 4).
            if !(touch_row && selected) {
                let badges = self
                    .ui
                    .addon_host
                    .explorer_badges_for(&crate::addons::doc_bridge::ref_id(r));
                if !badges.is_empty() {
                    let min_x = text_pos.x + name_w + if plus.is_some() { 26.0 } else { 8.0 };
                    let mut right_x = rect.max.x - if is_starter_gui { 28.0 } else { 6.0 };
                    let font = egui::FontId::proportional(10.0);
                    for (bi, badge) in badges.iter().rev().enumerate() {
                        let fg = if selected {
                            sel_fg
                        } else {
                            badge.color.unwrap_or_else(theme::text_dim)
                        };
                        let galley = ui.fonts_mut(|f| {
                            f.layout_no_wrap(badge.text.clone(), font.clone(), fg)
                        });
                        let pill_w = galley.size().x + 10.0;
                        let pill_h = 14.0_f32.min(rect.height() - 4.0).max(10.0);
                        if right_x - pill_w < min_x {
                            break;
                        }
                        let pill_rect = Rect::from_min_max(
                            Pos2::new(right_x - pill_w, rect.center().y - pill_h * 0.5),
                            Pos2::new(right_x, rect.center().y + pill_h * 0.5),
                        );
                        let bg = if selected {
                            selection_chip_bg(sel_bg, if sel_is_light { 26 } else { 36 })
                        } else if let Some(c) = badge.color {
                            Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 32)
                        } else {
                            theme::active_tab()
                        };
                        let border = if selected {
                            selection_chip_bg(sel_bg, if sel_is_light { 60 } else { 80 })
                        } else if let Some(c) = badge.color {
                            Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 110)
                        } else {
                            theme::divider()
                        };
                        painter.rect_filled(pill_rect, 3.0, bg);
                        painter.rect_stroke(
                            pill_rect,
                            3.0,
                            egui::Stroke::new(0.75, border),
                            egui::StrokeKind::Inside,
                        );
                        let text_origin = Pos2::new(
                            pill_rect.min.x + 5.0,
                            pill_rect.center().y - galley.size().y * 0.5,
                        );
                        painter.galley(text_origin, galley, fg);
                        if let Some(tip) = &badge.tooltip {
                            if ui.rect_contains_pointer(pill_rect) {
                                ui.interact(
                                    pill_rect,
                                    egui::Id::new(("exp_badge", r, bi)),
                                    Sense::hover(),
                                )
                                .on_hover_text(tip);
                            }
                        }
                        right_x = pill_rect.min.x - 4.0;
                    }
                }
            }
        }

        // Touch long-press on any Explorer row opens its context menu (works in
        // both Mobile UI and Desktop UI on touch devices).
        let touch = mobile || rustudio_core::rustudio_settings::touch_device();
        let inline_btn_down = eye.as_ref().is_some_and(|b| b.is_pointer_button_down_on())
            || plus.as_ref().is_some_and(|b| b.is_pointer_button_down_on())
            || mob_more.as_ref().is_some_and(|b| b.is_pointer_button_down_on())
            || mob_rename.as_ref().is_some_and(|b| b.is_pointer_button_down_on())
            || mob_delete.as_ref().is_some_and(|b| b.is_pointer_button_down_on())
            || mob_drag.as_ref().is_some_and(|b| b.is_pointer_button_down_on());
        let mut long_press_opened = false;
        if touch
            && !renaming
            && !inline_btn_down
            && self.explorer.drag_select.is_none()
            && !egui::DragAndDrop::has_any_payload(ui.ctx())
        {
            let (primary_down, press_origin, cur_pos) = ui.input(|i| {
                (
                    i.pointer.primary_down(),
                    i.pointer.press_origin(),
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                )
            });
            let row_pressed = primary_down
                && (resp.is_pointer_button_down_on()
                    || press_origin.is_some_and(|o| {
                        rect.contains(o) && ui.ctx().layer_id_at(o) == Some(ui.layer_id())
                    }));
            if row_pressed {
                match self.explorer.long_press {
                    Some((lp_r, started, origin, fired)) if lp_r == r => {
                        if !fired {
                            if cur_pos.is_some_and(|p| p.distance(origin) > 10.0) {
                                self.explorer.long_press = None;
                            } else {
                                let elapsed = started.elapsed().as_secs_f32();
                                if elapsed >= 0.42 {
                                    self.explorer.long_press = Some((r, started, origin, true));
                                    self.explorer.suppress_click = Some(r);
                                    long_press_opened = true;
                                    crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                                    ui.ctx().request_repaint();
                                } else {
                                    let t = ((elapsed - 0.12) / 0.30).clamp(0.0, 1.0);
                                    if t > 0.0 {
                                        let prog = Rect::from_min_size(
                                            rect.min,
                                            Vec2::new(rect.width() * t, rect.height()),
                                        );
                                        painter.rect_filled(prog, 0.0, theme::accent().gamma_multiply(0.18));
                                    }
                                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(32));
                                }
                            }
                        }
                    }
                    None => {
                        if let Some(origin) = press_origin.or(cur_pos).filter(|o| rect.contains(*o)) {
                            self.explorer.long_press = Some((r, Instant::now(), origin, false));
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(40));
                        }
                    }
                    _ => {}
                }
            }
        }
        let mob_more_clicked = mob_more.as_ref().is_some_and(|b| b.clicked());
        if mob_more_clicked {
            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
        }

        // Interaction.
        if let Some(e) = eye.filter(|e| e.clicked()) {
            let _ = e;
            actions.push(RowAction::ToggleShowDevelopmentGui);
            return;
        }
        if let Some(p) = plus.filter(|p| p.clicked()) {
            actions.push(RowAction::InsertDialog(r, p.rect.right_bottom()));
            return;
        }
        if mob_rename.is_some_and(|b| b.clicked()) {
            actions.push(RowAction::StartRename(r));
            return;
        }
        if mob_delete.is_some_and(|b| b.clicked()) {
            actions.push(RowAction::Action("delete"));
            return;
        }
        let suppress_this_click = self.explorer.suppress_click == Some(r);
        if resp.clicked() && !suppress_this_click {
            let on_tri = has_children && resp.interact_pointer_pos().is_some_and(|p| tri_hit_rect.contains(p));
            if on_tri {
                actions.push(RowAction::Toggle(r));
            } else {
                let m = ui.input(|i| i.modifiers);
                let toggle = m.command || ((mobile || touch_multi) && self.explorer.multi_select);
                actions.push(RowAction::Click(r, toggle, m.shift));
            }
        }
        if resp.double_clicked() {
            if matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                actions.push(RowAction::OpenScript(r));
            } else {
                actions.push(RowAction::StartRename(r));
            }
        }
        if let Some(g) = mob_drag.as_ref() {
            if g.drag_started() {
                let refs = if selected { self.game.doc.selection.clone() } else { vec![r] };
                g.dnd_set_drag_payload(DragRefs(refs));
            }
        }
        if resp.drag_started() {
            // Several selected objects drag together (Studio). Keep the current
            // selection intact when dragging an unselected row so the user can
            // drop it onto a Properties Ref field (e.g. RopeConstraint.Attachment1)
            // without switching Properties away; plugin widgets sync Selection on
            // hover/drop (plugin_host/widgets_ui.rs).
            let refs = if selected { self.game.doc.selection.clone() } else { vec![r] };
            resp.dnd_set_drag_payload(DragRefs(refs));
        }
        // A Toolbox card dropped on this row: inserted into it.
        if resp.dnd_hover_payload::<crate::toolbox::ui::ToolboxDrag>().is_some() {
            painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, rustudio_engine::theme::select()), egui::StrokeKind::Inside);
        }
        // (egui's dnd_release_payload takes whatever payload there is, of
        // any type: ask only for the kind being carried, or an Explorer drag
        // released here would be eaten by the Toolbox's check)
        if egui::DragAndDrop::has_payload_of_type::<crate::toolbox::ui::ToolboxDrag>(ui.ctx()) {
            if let Some(p) = resp.dnd_release_payload::<crate::toolbox::ui::ToolboxDrag>() {
                self.toolbox_insert(p.0, crate::toolbox::insert::Target::Parent(r));
            }
        }
        if egui::DragAndDrop::has_payload_of_type::<DragRefs>(ui.ctx()) {
            if let Some(p) = resp.dnd_release_payload::<DragRefs>().or_else(|| {
                (drag_over_row && ui.input(|i| i.pointer.any_released()))
                    .then(|| egui::DragAndDrop::take_payload::<DragRefs>(ui.ctx()))
                    .flatten()
            }) {
                let target = match drop.unwrap_or(Drop::Into) {
                    Drop::Into => r,
                    // Above / below: beside this row, in its parent (Studio then
                    // orders siblings by ExplorerOrder and name).
                    Drop::Above | Drop::Below => parent,
                };
                actions.push(RowAction::Reparent(p.0.clone(), target));
            }
        }
        let script = matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript");
        let can_paste = self.has_paste_data();
        let open_cmd = if resp.secondary_clicked() || long_press_opened || mob_more_clicked {
            Some(egui::SetOpenCommand::Bool(true))
        } else if resp.clicked() && !suppress_this_click {
            Some(egui::SetOpenCommand::Bool(false))
        } else {
            None
        };
        let close_behavior = if suppress_this_click {
            egui::PopupCloseBehavior::IgnoreClicks
        } else if touch {
            egui::PopupCloseBehavior::CloseOnClickOutside
        } else {
            egui::PopupCloseBehavior::CloseOnClick
        };
        egui::Popup::menu(&resp)
            .open_memory(open_cmd)
            .close_behavior(close_behavior)
            .at_pointer_fixed()
            .show(|ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.set_min_width(if touch { 180.0 } else { 200.0 });
            if !selected {
                actions.push(RowAction::Click(r, false, false));
            }
            let item = |ui: &mut egui::Ui, label: &str, enabled: bool| ui.add_enabled(enabled, egui::Button::new(label)).clicked();
            if item(ui, "Cut", true) {
                actions.push(RowAction::Action("cut"));
                ui.close();
            }
            if item(ui, "Copy", true) {
                actions.push(RowAction::Action("copy"));
                ui.close();
            }
            if can_paste && item(ui, "Paste Into", true) {
                actions.push(RowAction::Action("paste_into"));
                ui.close();
            }
            ui.add_enabled_ui(false, |ui| ui.menu_button("Copy As", |_| {}));
            ui.separator();
            if item(ui, "Duplicate", true) {
                actions.push(RowAction::Action("duplicate"));
                ui.close();
            }
            if item(ui, "Delete", true) {
                actions.push(RowAction::Action("delete"));
                ui.close();
            }
            if item(ui, "Rename", true) {
                actions.push(RowAction::StartRename(r));
                ui.close();
            }
            ui.separator();
            let group_label = if self.game.doc.should_group_as_frame(&self.game.doc.selection) {
                "Group as Frame"
            } else {
                "Group as Model"
            };
            if item(ui, group_label, true) {
                actions.push(RowAction::Action("group"));
                ui.close();
            }
            if item(ui, "Group as Folder", true) {
                actions.push(RowAction::GroupFolder);
                ui.close();
            }
            if matches!(class.as_str(), "Model" | "Folder") && item(ui, "Ungroup", true) {
                actions.push(RowAction::Action("ungroup"));
                ui.close();
            }
            let csg_sel: &[Ref] = if selected { &self.game.doc.selection } else { std::slice::from_ref(&r) };
            let edit_ok = !self.game.is_playing();
            let can_union = edit_ok
                && csg_sel.len() >= 2
                && csg_sel.iter().all(|&x| rustudio_engine::runtime::domains::geometry::ops::is_csg_part(&self.game.doc, x));
            let can_negate = edit_ok
                && !csg_sel.is_empty()
                && csg_sel.iter().all(|&x| rustudio_engine::runtime::domains::geometry::ops::is_csg_part(&self.game.doc, x));
            let can_separate = edit_ok
                && !csg_sel.is_empty()
                && csg_sel.iter().all(|&x| rustudio_engine::runtime::domains::geometry::ops::is_part_operation(&self.game.doc, x));
            let any_csg = can_union || can_negate || can_separate;
            ui.add_enabled_ui(any_csg, |ui| {
                ui.menu_button("Solid Modeling", |ui| {
                    if item(ui, "Union", can_union) {
                        actions.push(RowAction::Action("union"));
                        ui.close();
                    }
                    if item(ui, "Intersect", can_union) {
                        actions.push(RowAction::Action("intersect"));
                        ui.close();
                    }
                    if item(ui, "Negate", can_negate) {
                        actions.push(RowAction::Action("negate"));
                        ui.close();
                    }
                    if item(ui, "Separate", can_separate) {
                        actions.push(RowAction::Action("separate"));
                        ui.close();
                    }
                });
            });
            ui.menu_button("Insert", |ui| {
                if item(ui, "Insert Part", true) {
                    actions.push(RowAction::Insert("Part", r));
                    ui.close();
                }
                if item(ui, "Insert Object…", true) {
                    let at = ui.ctx().pointer_hover_pos().unwrap_or_default();
                    actions.push(RowAction::InsertDialog(r, at));
                    ui.close();
                }
                if item(ui, "Import Roblox Model", true) {
                    actions.push(RowAction::ImportModel(r));
                    ui.close();
                }
            });
            ui.menu_button("Hierarchy", |ui| {
                if item(ui, "Select Children", true) {
                    actions.push(RowAction::SelectChildren(r));
                    ui.close();
                }
            });
            ui.separator();
            if item(ui, "Zoom to", true) {
                actions.push(RowAction::Action("focus"));
                ui.close();
            }
            if item(ui, "Add Comment…", true) {
                actions.push(RowAction::OpenComments(r));
                ui.close();
            }
            item(ui, "Show Orientation Indicator", false);
            ui.separator();
            item(ui, "Convert to Package", false);
            if touch {
                if item(ui, "Save to Roblox…", true) {
                    actions.push(RowAction::SaveSelectionToRoblox);
                    ui.close();
                }
            }
            ui.menu_button("Save / Export", |ui| {
                if item(ui, "Save to Roblox…", true) {
                    actions.push(RowAction::SaveSelectionToRoblox);
                    ui.close();
                }
                if item(ui, "Export as OBJ…", true) {
                    actions.push(RowAction::ExportObj);
                    ui.close();
                }
                if item(ui, "Export as glTF…", true) {
                    actions.push(RowAction::ExportGltf);
                    ui.close();
                }
                if item(ui, "Export Model and Assets (.zip)…", true) {
                    actions.push(RowAction::Action("export_bundle"));
                    ui.close();
                }
                for asset in rustudio_core::asset_import::exportable_assets_of(&self.game.doc, r) {
                    if item(ui, asset.menu_label, true) {
                        actions.push(RowAction::ExportAssetFile(asset));
                        ui.close();
                    }
                }
                if item(ui, "Save to File…", true) {
                    actions.push(RowAction::SaveSelection);
                    ui.close();
                }
                ui.separator();
                if item(ui, "Publish as Plugin…", true) {
                    actions.push(RowAction::PublishAsPlugin);
                    ui.close();
                }
            });
            if script {
                ui.separator();
                if item(ui, "Edit Source", true) {
                    actions.push(RowAction::OpenScript(r));
                    ui.close();
                }
                if item(ui, "View Bytecode", true) {
                    actions.push(RowAction::ViewBytecode(r));
                    ui.close();
                }
            }
            let eff_sel: Vec<Ref> = if selected {
                self.game.doc.selection.clone()
            } else {
                vec![r]
            };
            let addon_actions = self
                .ui
                .addon_host
                .explorer_context_actions_for(&class, eff_sel.len());
            if !addon_actions.is_empty() {
                ui.separator();
                if addon_actions.len() <= 3 {
                    for act in addon_actions {
                        if item(ui, &act.title, true) {
                            actions.push(RowAction::AddonContextAction(
                                act.full_id,
                                r,
                                eff_sel.clone(),
                            ));
                            ui.close();
                        }
                    }
                } else {
                    ui.menu_button("Addons", |ui| {
                        for act in addon_actions {
                            if item(ui, &act.title, true) {
                                actions.push(RowAction::AddonContextAction(
                                    act.full_id,
                                    r,
                                    eff_sel.clone(),
                                ));
                                ui.close();
                            }
                        }
                    });
                }
            }
            ui.separator();
            if item(ui, "Help", true) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!(
                    "https://create.roblox.com/docs/reference/engine/classes/{class}"
                )));
                ui.close();
            }
        });
        if let Some(pick) = self.props.ref_pick.as_ref() {
            let ok = self.ref_pick_accepts(r);
            if resp.hovered() {
                let stroke = if ok {
                    theme::select()
                } else {
                    theme::error()
                };
                painter.rect_stroke(rect, 0.0, egui::Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
                ui.ctx().set_cursor_icon(if ok {
                    egui::CursorIcon::Crosshair
                } else {
                    egui::CursorIcon::NotAllowed
                });
            }
            let tip = if ok {
                format!("Click to assign {} to {}", name, pick.prop)
            } else {
                format!("{class} (expected {})", pick.expected_class)
            };
            resp.on_hover_text_at_pointer(RichText::new(tip).small());
        } else {
            resp.on_hover_text_at_pointer(RichText::new(class).small());
        }
    }

    fn apply_row_action(&mut self, a: RowAction, rows: &[(Ref, usize)]) {
        match a {
            RowAction::Toggle(r) => {
                if !self.explorer.expanded.remove(&r) {
                    self.explorer.expanded.insert(r);
                }
            }
            RowAction::Click(r, toggle, range) => {
                if self.props.ref_pick.is_some() {
                    if !self.commit_ref_pick(r) {
                        if let Some(pk) = self.props.ref_pick.as_ref() {
                            self.warn(format!("Cannot assign to {}: expected {}", pk.prop, pk.expected_class));
                        }
                    }
                    return;
                }
                if range {
                    let anchor = self.explorer.anchor.unwrap_or(r);
                    let a = rows.iter().position(|(x, _)| *x == anchor);
                    let b = rows.iter().position(|(x, _)| *x == r);
                    if let (Some(a), Some(b)) = (a, b) {
                        let (lo, hi) = (a.min(b), a.max(b));
                        self.game.doc.selection = rows[lo..=hi].iter()
                            .filter(|(x, _)| self.explorer.filter.trim().is_empty() || self.explorer.matches.contains(x))
                            .map(|(x, _)| *x).collect();
                        return;
                    }
                }
                if toggle {
                    if let Some(pos) = self.game.doc.selection.iter().position(|s| *s == r) {
                        self.game.doc.selection.remove(pos);
                    } else {
                        self.game.doc.selection.push(r);
                    }
                } else {
                    self.game.doc.selection = vec![r];
                }
                self.explorer.anchor = Some(r);
            }
            RowAction::ClearSelection => {
                if self.props.ref_pick.take().is_some() {
                    return;
                }
                self.game.doc.selection.clear();
            }
            RowAction::StartRename(r) => {
                self.start_explorer_rename(r);
            }
            RowAction::Rename(r, name) => {
                self.explorer.renaming = None;
                self.explorer.rename_select_all = false;
                let name = name.trim();
                if !name.is_empty() {
                    self.game.doc.rename(r, name);
                }
            }
            RowAction::Reparent(refs, parent) => {
                if refs.iter().all(|r| self.game.doc.dom.get_by_ref(*r).is_some_and(|i| i.parent() == parent)) {
                    return; // dropped beside itself: nothing moves
                }
                let n = self.game.doc.reparent(&refs, parent);
                if n > 0 {
                    self.explorer.expanded.insert(parent);
                    let pname = self.game.doc.dom.get_by_ref(parent).map(|i| i.name.clone()).unwrap_or_default();
                    self.info(format!("Moved {n} object(s) into {pname}"));
                } else if !refs.contains(&parent) {
                    self.warn("Cannot move there (services, the root, or into its own descendant)");
                }
            }
            RowAction::Insert(class, parent) => {
                if rustudio_core::rustudio_settings::explorer_expand_selection() {
                    self.explorer.expanded.insert(parent);
                }
                self.insert_class(class, parent);
            }
            RowAction::InsertDialog(parent, at) => {
                if rustudio_core::rustudio_settings::explorer_expand_selection() {
                    self.explorer.expanded.insert(parent);
                }
                self.open_insert_popup(parent, at);
            }
            RowAction::ImportModel(parent) => {
                self.game.doc.selection = vec![parent];
                self.insert_from_file();
            }
            RowAction::SaveSelectionToRoblox => self.save_selection_to_roblox(),
            RowAction::SaveSelection => self.save_selection(),
            RowAction::ExportObj => self.export_obj_selection(),
            RowAction::ExportGltf => self.export_gltf_selection(),
            RowAction::ExportAssetFile(asset) => self.export_asset_file(asset),
            RowAction::PublishAsPlugin => self.publish_as_plugin(),
            RowAction::GroupFolder => {
                let sel = self.game.doc.selection.clone();
                if let Some(f) = self.game.doc.group_as(&sel, "Folder") {
                    self.select(vec![f]);
                }
            }
            RowAction::Action(act) => self.run_action(act),
            RowAction::SelectChildren(r) => {
                let kids = sorted_children(&self.game.doc, r);
                self.explorer.expanded.insert(r);
                self.game.doc.selection = kids;
            }
            RowAction::OpenScript(r) => {
                self.open_script.push(r);
            }
            RowAction::ViewBytecode(r) => {
                self.bytecode_panel.inspect_script(r, false);
                self.ui.panel_requests.push((crate::app::Tab::Bytecode, Some(true)));
            }
            RowAction::OpenComments(r) => {
                self.part_comments.open_composer(r);
                self.switch_to_viewport = true;
            }
            RowAction::ToggleShowDevelopmentGui => {
                let next = !self.starter_gui_shown();
                self.set_starter_gui_shown(next);
            }
            RowAction::AddonContextAction(full_id, target, sel_refs) => {
                let target_id = crate::addons::doc_bridge::ref_id(target);
                let sel_ids: Vec<String> = sel_refs
                    .into_iter()
                    .map(crate::addons::doc_bridge::ref_id)
                    .collect();
                self.ui
                    .addon_host
                    .invoke_explorer_context_action(&full_id, &target_id, &sel_ids);
                self.apply_addon_doc_commands();
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TouchRowActionsLayout {
    more: bool,
    plus: bool,
    drag: bool,
    delete: bool,
    rename: bool,
}

fn plan_touch_row_actions(
    avail_w: f32,
    depth: usize,
    btn_sz: f32,
    btn_step: f32,
    grip_w: f32,
    grip_gap: f32,
) -> TouchRowActionsLayout {
    let mut layout = TouchRowActionsLayout {
        more: false,
        plus: false,
        drag: false,
        delete: false,
        rename: false,
    };
    let mut used = 0.0_f32;
    let gap = (btn_step - btn_sz).max(0.0);
    let mut try_take = |w: f32, extra_gap: f32| -> bool {
        let add = if used == 0.0 { w } else { extra_gap + w };
        if used + add <= avail_w + 0.5 {
            used += add;
            true
        } else {
            false
        }
    };
    if !try_take(btn_sz, gap) {
        return layout;
    }
    layout.more = true;
    if try_take(btn_sz, gap) {
        layout.plus = true;
    }
    if depth > 0 && try_take(grip_w, grip_gap) {
        layout.drag = true;
    }
    if depth > 0 && try_take(btn_sz, gap) {
        layout.delete = true;
    }
    if try_take(btn_sz, gap) {
        layout.rename = true;
    }
    layout
}

enum RowAction {
    Toggle(Ref),
    Click(Ref, bool, bool),
    ClearSelection,
    StartRename(Ref),
    Rename(Ref, String),
    Reparent(Vec<Ref>, Ref),
    Insert(&'static str, Ref),
    InsertDialog(Ref, Pos2),
    ImportModel(Ref),
    GroupFolder,
    SaveSelectionToRoblox,
    SaveSelection,
    ExportObj,
    ExportGltf,
    ExportAssetFile(rustudio_core::asset_import::ExportableAsset),
    PublishAsPlugin,
    Action(&'static str),
    SelectChildren(Ref),
    OpenScript(Ref),
    ViewBytecode(Ref),
    OpenComments(Ref),
    ToggleShowDevelopmentGui,
    AddonContextAction(String, Ref, Vec<Ref>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    #[test]
    fn search_keeps_the_parent_chain() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let a = doc.insert(ws, InstanceBuilder::new("Folder").with_name("Outer"));
        let b = doc.insert(a, InstanceBuilder::new("Folder").with_name("Inner"));
        let hit = doc.insert(b, InstanceBuilder::new("TextButton").with_name("indexButton"));
        doc.insert(b, InstanceBuilder::new("Folder").with_name("Other"));
        let mut st = ExplorerState::default();
        st.filter = "indexbut".into();
        let (rows, open, matches) = flatten(&doc, &st);
        assert_eq!(matches, HashSet::from([hit]));
        let refs: Vec<Ref> = rows.iter().map(|r| r.0).collect();
        assert_eq!(refs, vec![ws, a, b, hit]);
        assert_eq!(rows.iter().map(|r| r.1).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert!(open.contains(&ws) && open.contains(&b) && !open.contains(&hit));
        // Cleared: the picked row stays reachable.
        st.filter.clear();
        st.expand_ancestors(&doc, hit);
        assert!(flatten(&doc, &st).0.iter().any(|r| r.0 == hit));
    }

    #[test]
    fn hidden_services_do_not_inflate_search_counts() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let hidden = doc.insert(doc.dom.root_ref(), InstanceBuilder::new("CorePackages"));
        let hit = doc.insert(ws, InstanceBuilder::new("Part").with_name("SearchCountTest"));
        doc.insert(hidden, InstanceBuilder::new("Part").with_name("SearchCountTest"));
        let mut st = ExplorerState::default();
        st.filter = "SearchCountTest".into();
        let (_, _, matches) = flatten(&doc, &st);
        assert_eq!(matches, HashSet::from([hit]));
    }

    #[test]
    fn f2_rename_focuses_and_selects_all() {
        let mut doc = Document::new_place();
        let ws = doc.default_parent();
        let part = doc.insert(ws, InstanceBuilder::new("Part").with_name("Baseplate"));
        let mut st = ExplorerState::default();
        assert!(st.start_rename(&doc, part));
        assert!(st.expanded.contains(&ws));
        assert_eq!(st.scroll_to, Some(part));

        let ctx = egui::Context::default();
        let edit_id = egui::Id::new(("explorer_rename_edit", part));
        let rect = egui::Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(160.0, 18.0));

        // Frame 1: starting rename immediately focuses the TextEdit and highlights the entire name.
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(matches!(explorer_rename_edit(&mut st, ui, part, rect), RenameOutcome::Editing));
        })
        .textures_delta
        .clear();
        assert!(ctx.memory(|m| m.has_focus(edit_id)), "rename TextEdit must be focused");
        let range = egui::text_edit::TextEditState::load(&ctx, edit_id)
            .and_then(|s| s.cursor.char_range())
            .expect("rename TextEdit must have a cursor range");
        let sorted = range.as_sorted_char_range();
        assert_eq!(
            (usize::from(sorted.start), usize::from(sorted.end)),
            (0, "Baseplate".chars().count()),
            "entire instance name must be highlighted"
        );

        // Frame 2: typing replaces the highlighted name, Enter commits it.
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Text("Floor".into()));
        input.events.push(egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut outcome = RenameOutcome::Editing;
        ctx.run_ui(input, |ui| {
            outcome = explorer_rename_edit(&mut st, ui, part, rect);
        })
        .textures_delta
        .clear();
        match outcome {
            RenameOutcome::Committed(name) => assert_eq!(name, "Floor"),
            _ => panic!("expected rename commit"),
        }
    }

    #[test]
    fn touch_row_actions_budget_fits_narrow_and_wide_panes() {
        // Ultra-narrow pane: nothing fits inside budget (caller still keeps `more` if icon has room).
        let tiny = plan_touch_row_actions(12.0, 1, 20.0, 23.0, 26.0, 4.0);
        assert_eq!(tiny, TouchRowActionsLayout { more: false, plus: false, drag: false, delete: false, rename: false });

        // Narrow tablet split-screen Explorer (~53px left after label): only More + Plus fit, never overlapping label.
        let narrow = plan_touch_row_actions(53.0, 1, 20.0, 23.0, 26.0, 4.0);
        assert_eq!(narrow, TouchRowActionsLayout { more: true, plus: true, drag: false, delete: false, rename: false });

        // Medium pane (~80px left): More + Plus + Drag grip fit.
        let med = plan_touch_row_actions(80.0, 1, 20.0, 23.0, 26.0, 4.0);
        assert_eq!(med, TouchRowActionsLayout { more: true, plus: true, drag: true, delete: false, rename: false });

        // Wide pane (~140px left): all 5 buttons fit for non-root rows.
        let wide = plan_touch_row_actions(140.0, 1, 20.0, 23.0, 26.0, 4.0);
        assert_eq!(wide, TouchRowActionsLayout { more: true, plus: true, drag: true, delete: true, rename: true });

        // Root service row (depth == 0) never gets drag or delete.
        let root = plan_touch_row_actions(140.0, 0, 20.0, 23.0, 26.0, 4.0);
        assert_eq!(root, TouchRowActionsLayout { more: true, plus: true, drag: false, delete: false, rename: true });
    }

    #[test]
    fn selection_foreground_keeps_high_contrast_in_light_and_dark_themes() {
        // Studio Light (`studio-light.toml`): pale blue selection fill with white selection_text
        // must resolve to dark `text` instead of low-contrast white.
        let light_sel_bg = Color32::from_rgb(0xcc, 0xe2, 0xff);
        let light_text = Color32::from_rgb(0x1b, 0x1d, 0x22);
        let light_dim = Color32::from_rgb(0x5c, 0x62, 0x70);
        let light_fg = contrast_fg_pair(light_sel_bg, Color32::WHITE, light_text);
        assert_eq!(light_fg, light_text);
        assert!(contrast_ratio(light_fg, light_sel_bg) >= 7.0);
        let light_caret = selection_dim_fg_for(light_sel_bg, Color32::WHITE, light_text, light_dim);
        assert!(contrast_ratio(light_caret, light_sel_bg) >= 4.0);

        // Studio Dark: dark blue selection fill keeps white selection_text.
        let dark_sel_bg = theme::defaults::SELECT_BG;
        let dark_fg = contrast_fg_pair(dark_sel_bg, Color32::WHITE, theme::defaults::TEXT);
        assert_eq!(dark_fg, Color32::WHITE);
        assert!(contrast_ratio(dark_fg, dark_sel_bg) >= 7.0);
        let dark_caret = selection_dim_fg_for(dark_sel_bg, Color32::WHITE, theme::defaults::TEXT, theme::defaults::TEXT_DIM);
        assert!(contrast_ratio(dark_caret, dark_sel_bg) >= 4.5);
    }

    // These tests temporarily override the same process-wide input settings.
    static UI_MODE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn touch_desktop_rows_match_show_rows_stride_without_bottom_gap() {
        let _mode = UI_MODE.lock().unwrap_or_else(|e| e.into_inner());
        struct RestoreUiMode {
            prev_mobile: bool,
            prev_touch: bool,
        }
        impl std::ops::Drop for RestoreUiMode {
            fn drop(&mut self) {
                rustudio_core::rustudio_settings::set_mobile_ui_session(self.prev_mobile);
                rustudio_core::rustudio_settings::set_touch_device(self.prev_touch);
            }
        }
        let _restore = RestoreUiMode {
            prev_mobile: rustudio_core::rustudio_settings::mobile_ui(),
            prev_touch: rustudio_core::rustudio_settings::touch_device(),
        };
        rustudio_core::rustudio_settings::set_mobile_ui_session(false);
        rustudio_core::rustudio_settings::set_touch_device(true);
        assert_eq!(explorer_row_h(), TOUCH_DESKTOP_ROW_H);

        let ctx = egui::Context::default();
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = Document::new_place();
        let sg = ed
            .game
            .doc
            .find_child(ed.game.doc.dom.root_ref(), "StarterGui")
            .expect("StarterGui exists");
        for i in 0..8 {
            ed.game.doc.insert(
                sg,
                InstanceBuilder::new("ScreenGui").with_name(format!("Gui{i}")),
            );
        }
        ed.explorer.expanded.insert(sg);

        let panel_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(260.0, 240.0));
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(panel_rect),
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ed.explorer_ui(ui);
                    });
            })
            .textures_delta
            .clear();
        }

        let rects = &ed.explorer.row_rects;
        assert!(rects.len() >= 4, "expected several drawn rows, got {}", rects.len());
        for pair in rects.windows(2) {
            let stride = pair[1].1.min.y - pair[0].1.min.y;
            assert!(
                (stride - TOUCH_DESKTOP_ROW_H).abs() < 0.01,
                "row stride {stride} must match TOUCH_DESKTOP_ROW_H ({TOUCH_DESKTOP_ROW_H})"
            );
        }
        let first_top = rects.first().unwrap().1.min.y;
        let last_bottom = rects.last().unwrap().1.max.y;
        assert!(
            last_bottom - first_top >= ed.explorer.view_h - 1.0,
            "drawn rows ({}..{}) must fill viewport height {} without a blank bottom gap",
            first_top,
            last_bottom,
            ed.explorer.view_h
        );
    }

    #[test]
    fn context_menu_items_show_hover_and_align_with_submenus() {
        let _mode = UI_MODE.lock().unwrap_or_else(|e| e.into_inner());
        struct RestoreUiMode {
            prev_mobile: bool,
            prev_touch: bool,
        }
        impl std::ops::Drop for RestoreUiMode {
            fn drop(&mut self) {
                rustudio_core::rustudio_settings::set_mobile_ui_session(self.prev_mobile);
                rustudio_core::rustudio_settings::set_touch_device(self.prev_touch);
            }
        }
        let _restore = RestoreUiMode {
            prev_mobile: rustudio_core::rustudio_settings::mobile_ui(),
            prev_touch: rustudio_core::rustudio_settings::touch_device(),
        };
        rustudio_core::rustudio_settings::set_mobile_ui_session(false);
        rustudio_core::rustudio_settings::set_touch_device(false);

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut harness = crate::app::Harness::test_empty();
        harness.no_plugins = true;
        harness.no_addons = true;
        let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, harness, false);
        let ed = &mut app.ed;
        ed.game.doc = Document::new_place();

        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 640.0));
        let run = |ed: &mut Editor, events: Vec<egui::Event>, time: f64| -> Vec<egui::epaint::ClippedShape> {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        ed.explorer_ui(ui);
                    });
            });
            out.textures_delta.clear();
            out.shapes
        };

        let mut t = 0.0;
        let _ = run(ed, Vec::new(), t);
        let row_pos = ed
            .explorer
            .row_rects
            .first()
            .expect("at least one Explorer row")
            .1
            .center();

        // Right-click the row to open its context menu.
        t += 0.05;
        let _ = run(
            ed,
            vec![
                egui::Event::PointerMoved(row_pos),
                egui::Event::PointerButton {
                    pos: row_pos,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            t,
        );
        t += 0.05;
        let _ = run(
            ed,
            vec![
                egui::Event::PointerMoved(row_pos),
                egui::Event::PointerButton {
                    pos: row_pos,
                    button: egui::PointerButton::Secondary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            t,
        );
        t += 0.05;
        let shapes = run(ed, vec![egui::Event::PointerMoved(row_pos)], t);

        fn find_text_rect(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Rect> {
            fn walk(shape: &egui::epaint::Shape, needle: &str) -> Option<Rect> {
                match shape {
                    egui::epaint::Shape::Text(ts) if ts.galley.text() == needle => {
                        Some(ts.galley.rect.translate(ts.pos.to_vec2()))
                    }
                    egui::epaint::Shape::Vec(v) => v.iter().find_map(|s| walk(s, needle)),
                    _ => None,
                }
            }
            shapes.iter().find_map(|cs| walk(&cs.shape, needle))
        }

        fn has_fill_covering(shapes: &[egui::epaint::ClippedShape], pt: Pos2, color: Color32) -> bool {
            fn walk(shape: &egui::epaint::Shape, pt: Pos2, color: Color32) -> bool {
                match shape {
                    egui::epaint::Shape::Rect(rs) => {
                        rs.fill == color && rs.rect.contains(pt)
                    }
                    egui::epaint::Shape::Vec(v) => v.iter().any(|s| walk(s, pt, color)),
                    _ => false,
                }
            }
            shapes.iter().any(|cs| walk(&cs.shape, pt, color))
        }

        let cut_rect = find_text_rect(&shapes, "Cut").expect("Cut item rendered");
        let copy_as_rect = find_text_rect(&shapes, "Copy As").expect("Copy As submenu rendered");
        let disabled_rect = find_text_rect(&shapes, "Show Orientation Indicator")
            .expect("disabled item rendered");

        // Regular items and submenu buttons must share the same left alignment.
        assert!(
            (cut_rect.min.x - copy_as_rect.min.x).abs() < 0.5,
            "Cut (x={}) and Copy As (x={}) must align horizontally",
            cut_rect.min.x,
            copy_as_rect.min.x
        );

        // Hovering an enabled item ("Cut") paints the hover highlight background.
        let cut_center = cut_rect.center();
        t += 0.05;
        let _ = run(ed, vec![egui::Event::PointerMoved(cut_center)], t);
        t += 0.05;
        let hovered_shapes = run(ed, vec![egui::Event::PointerMoved(cut_center)], t);
        assert!(
            has_fill_covering(&hovered_shapes, cut_center, theme::hover_bg()),
            "hovering Cut at {cut_center:?} must paint hover_bg {:?}",
            theme::hover_bg()
        );

        // Hovering a disabled item must NOT paint the hover highlight background.
        let disabled_center = disabled_rect.center();
        t += 0.05;
        let _ = run(ed, vec![egui::Event::PointerMoved(disabled_center)], t);
        t += 0.05;
        let disabled_shapes = run(ed, vec![egui::Event::PointerMoved(disabled_center)], t);
        assert!(
            !has_fill_covering(&disabled_shapes, disabled_center, theme::hover_bg()),
            "hovering disabled item must not paint hover_bg"
        );
    }
}
