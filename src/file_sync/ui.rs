//! Unified File Sync UI:
//! - Top-bar status button (directly toggles/focuses the File Sync dock panel — no popover).
//! - Single modern dockable `File Sync` panel unifying Sync/Changes/Attach/Export,
//!   Mapping, Sync Settings + Project Config (`rustudio.toml`), and Log.

use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, Vec2,
};
use rustudio_engine::{theme, ti};

#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;

use super::diff::{self, Row};
use super::plan::{Line, MapRow};
use super::settings::{AskDeletes, Initial, LogLevel, Prompts};
use super::{Reason, Status};
use crate::app::Editor;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tab {
    /// Sync status, pending diffs/conflicts, attach form, or inline project export.
    #[default]
    Sync,
    Mapping,
    Settings,
    Log,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SettingsSubtab {
    /// Global File Sync behavior (`file-sync.json`).
    #[default]
    Sync,
    /// Per-project configuration (`rustudio.toml`).
    Project,
}

const GREEN: Color32 = Color32::from_rgb(72, 199, 116);
const ADD: Color32 = Color32::from_rgb(98, 196, 122);
const MOD: Color32 = Color32::from_rgb(110, 168, 255);
const DEL: Color32 = Color32::from_rgb(236, 104, 98);
const ADD_BG: Color32 = Color32::from_rgb(28, 52, 37);
const DEL_BG: Color32 = Color32::from_rgb(60, 31, 34);
const LIVE: Color32 = Color32::from_rgb(208, 146, 36);

fn ago(t: std::time::Instant) -> String {
    let s = t.elapsed().as_secs();
    match s {
        0..=4 => "just now".into(),
        5..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        _ => format!("{}h ago", s / 3600),
    }
}

fn status_color(s: Status) -> Color32 {
    match s {
        Status::Off => theme::text_dim(),
        Status::Synced => GREEN,
        Status::Pending => theme::warn(),
        Status::Error => theme::error(),
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn letter(kind: &str) -> (&'static str, Color32) {
    match kind {
        "create" => ("A", ADD),
        "set" => ("M", MOD),
        "replace" => ("R", theme::warn()),
        _ => ("D", DEL),
    }
}

fn leaf(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

fn parent_path(path: &str) -> Option<&str> {
    path.rsplit_once('.').map(|(p, _)| p)
}

fn project_label(p: &std::path::Path) -> String {
    p.parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn open_in_file_manager(dir: &std::path::Path) {
    let _ = rustudio_core::platform::open_path(dir);
}

// ------------------------------------------------------------------ Reusable UI primitives

fn card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    let dark = theme::is_dark();
    let fill = if dark { theme::panel_dark() } else { theme::faint_bg() };
    let border = theme::divider().gamma_multiply(if dark { 0.85 } else { 0.95 });
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn tinted_card(ui: &mut egui::Ui, tint: Color32, body: impl FnOnce(&mut egui::Ui)) {
    let dark = theme::is_dark();
    egui::Frame::new()
        .fill(tint.gamma_multiply(if dark { 0.13 } else { 0.08 }))
        .stroke(Stroke::new(1.0, tint.gamma_multiply(if dark { 0.42 } else { 0.35 })))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(11, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn status_pill(ui: &mut egui::Ui, text: &str, col: Color32) {
    let dark = theme::is_dark();
    egui::Frame::new()
        .fill(col.gamma_multiply(if dark { 0.16 } else { 0.12 }))
        .stroke(Stroke::new(1.0, col.gamma_multiply(if dark { 0.35 } else { 0.30 })))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (dr, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                ui.painter().circle_filled(dr.center(), 2.8, col);
                ui.label(RichText::new(text).size(10.5).strong().color(col));
            });
        });
}

fn stat_pill(ui: &mut egui::Ui, text: &str, col: Color32) {
    let dark = theme::is_dark();
    egui::Frame::new()
        .fill(col.gamma_multiply(if dark { 0.16 } else { 0.11 }))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .font(FontId::monospace(10.5))
                    .strong()
                    .color(col),
            );
        });
}

fn pill_toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let enabled = ui.is_enabled();
    let size = Vec2::new(34.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if enabled && resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let p = ui.painter();
    let r = rect.height() * 0.5;
    let accent = theme::accent();
    let mut bg = if *on {
        if resp.hovered() && enabled { accent.gamma_multiply(1.1) } else { accent }
    } else if resp.hovered() && enabled {
        theme::hover_bg().gamma_multiply(1.3)
    } else {
        theme::divider().gamma_multiply(1.25)
    };
    let mut knob = Color32::WHITE;
    if !enabled {
        bg = bg.gamma_multiply(0.45);
        knob = knob.gamma_multiply(0.55);
    }
    p.rect_filled(rect, r, bg);
    let knob_x = if *on { rect.max.x - r } else { rect.min.x + r };
    p.circle_filled(Pos2::new(knob_x, rect.center().y), r - 2.5, knob);
    resp
}

fn setting_split_row(
    ui: &mut egui::Ui,
    ctrl_w: f32,
    title: &str,
    subtitle: &str,
    control: impl FnOnce(&mut egui::Ui),
) {
    let enabled = ui.is_enabled();
    let total_w = ui.available_width();
    let gap = 12.0;
    let text_w = (total_w - ctrl_w - gap).max(60.0);
    let title_col = if enabled { theme::text() } else { theme::text_dim() };
    let sub_col = theme::text_dim().gamma_multiply(if enabled { 1.0 } else { 0.65 });

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_min_width(text_w);
                ui.set_max_width(text_w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(title).size(12.5).color(title_col)).wrap());
                if !subtitle.is_empty() {
                    ui.add(egui::Label::new(RichText::new(subtitle).size(11.0).color(sub_col)).wrap());
                }
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            control(ui);
        });
    });
}

fn toggle_setting(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    setting_split_row(ui, 36.0, title, subtitle, |ui| {
        changed = pill_toggle(ui, value).changed();
    });
    changed
}

fn combo_setting<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    subtitle: &str,
    value: &mut T,
    options: &[(T, &str)],
) {
    let label = options
        .iter()
        .find(|(o, _)| o == value)
        .map(|(_, l)| *l)
        .unwrap_or("");
    if ui.available_width() < 290.0 {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add(egui::Label::new(RichText::new(title).size(12.5).color(theme::text())).wrap());
        if !subtitle.is_empty() {
            ui.add(egui::Label::new(RichText::new(subtitle).size(11.0).color(theme::text_dim())).wrap());
        }
        ui.add_space(3.0);
        egui::ComboBox::from_id_salt(id)
            .width(ui.available_width().min(200.0))
            .selected_text(RichText::new(label).size(12.0))
            .show_ui(ui, |ui| {
                for (o, l) in options {
                    ui.selectable_value(value, *o, *l);
                }
            });
    } else {
        setting_split_row(ui, 140.0, title, subtitle, |ui| {
            egui::ComboBox::from_id_salt(id)
                .width(126.0)
                .selected_text(RichText::new(label).size(12.0))
                .show_ui(ui, |ui| {
                    for (o, l) in options {
                        ui.selectable_value(value, *o, *l);
                    }
                });
        });
    }
}

fn number_setting(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    value: &mut usize,
    range: std::ops::RangeInclusive<usize>,
    suffix: &str,
) {
    let ctrl_w = if suffix.is_empty() { 64.0 } else { 112.0 };
    if ui.available_width() < 260.0 {
        let enabled = ui.is_enabled();
        let title_col = if enabled { theme::text() } else { theme::text_dim() };
        let sub_col = theme::text_dim().gamma_multiply(if enabled { 1.0 } else { 0.65 });
        ui.add(egui::Label::new(RichText::new(title).size(12.5).color(title_col)).wrap());
        if !subtitle.is_empty() {
            ui.add(egui::Label::new(RichText::new(subtitle).size(11.0).color(sub_col)).wrap());
        }
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(value).range(range));
            if !suffix.is_empty() {
                ui.label(RichText::new(suffix).size(11.0).color(theme::text_dim()));
            }
        });
    } else {
        setting_split_row(ui, ctrl_w, title, subtitle, |ui| {
            if !suffix.is_empty() {
                ui.label(RichText::new(suffix).size(11.0).color(theme::text_dim()));
            }
            ui.add(egui::DragValue::new(value).range(range));
        });
    }
}

fn icon_btn(ui: &mut egui::Ui, icon: &str, tip: &str, tint: Option<Color32>) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, CornerRadius::same(5), theme::hover_bg());
    }
    let col = tint.unwrap_or_else(|| if resp.hovered() { theme::text() } else { theme::text_dim() });
    ti::paint(ui.painter(), r.shrink(4.5), icon, col);
    resp.on_hover_text(tip)
}

fn primary_btn(ui: &mut egui::Ui, label: &str, fill: Color32, full_width: bool) -> egui::Response {
    let mut b = egui::Button::new(
        RichText::new(label)
            .size(12.5)
            .strong()
            .color(theme::text_on(fill)),
    )
    .fill(fill)
    .corner_radius(CornerRadius::same(6));
    b = if full_width {
        b.min_size(Vec2::new(ui.available_width(), 30.0))
    } else {
        b.min_size(Vec2::new(0.0, 26.0))
    };
    ui.add(b)
}

fn secondary_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let dark = theme::is_dark();
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(theme::text()))
            .fill(if dark { theme::panel_alt() } else { theme::panel() })
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 26.0)),
    )
}

fn icon_chip_btn(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    let dark = theme::is_dark();
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(12.0),
        theme::text(),
    );
    let w = galley.size().x + 30.0;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click());
    let bg = if resp.hovered() {
        theme::hover_bg()
    } else if dark {
        theme::panel_alt()
    } else {
        theme::panel()
    };
    ui.painter().rect_filled(r, CornerRadius::same(6), bg);
    ui.painter().rect_stroke(
        r,
        CornerRadius::same(6),
        Stroke::new(1.0, theme::divider()),
        StrokeKind::Inside,
    );
    let icon_r = Rect::from_center_size(Pos2::new(r.min.x + 13.0, r.center().y), Vec2::splat(13.0));
    ti::paint(ui.painter(), icon_r, icon, theme::text_dim());
    ui.painter().galley(
        Pos2::new(r.min.x + 23.0, r.center().y - galley.size().y * 0.5),
        galley,
        theme::text(),
    );
    resp
}

fn segmented_choice<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    let mut changed = false;
    let dark = theme::is_dark();
    let total_w = ui.available_width();
    let h = 26.0;
    let (track, _) = ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
    ui.painter().rect_filled(
        track,
        CornerRadius::same(6),
        if dark { theme::bg() } else { theme::panel_alt() },
    );
    ui.painter().rect_stroke(
        track,
        CornerRadius::same(6),
        Stroke::new(1.0, theme::divider().gamma_multiply(0.75)),
        StrokeKind::Inside,
    );
    let inner = track.shrink(2.0);
    let seg_w = inner.width() / options.len().max(1) as f32;
    for (idx, (opt, label)) in options.iter().enumerate() {
        let seg = Rect::from_min_size(
            Pos2::new(inner.min.x + seg_w * idx as f32, inner.min.y),
            Vec2::new(seg_w, inner.height()),
        );
        let resp = ui.interact(seg, egui::Id::new((id, idx)), Sense::click());
        let active = *value == *opt;
        if active {
            ui.painter().rect_filled(
                seg,
                CornerRadius::same(4),
                if dark { theme::panel_alt() } else { theme::panel() },
            );
            ui.painter().rect_stroke(
                seg,
                CornerRadius::same(4),
                Stroke::new(1.0, theme::divider()),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(seg, CornerRadius::same(4), theme::hover_bg().gamma_multiply(0.6));
        }
        let col = if active || resp.hovered() {
            theme::text()
        } else {
            theme::text_dim()
        };
        ui.painter_at(seg).text(
            seg.center(),
            egui::Align2::CENTER_CENTER,
            *label,
            FontId::proportional(11.5),
            col,
        );
        if resp.clicked() && !active {
            *value = *opt;
            changed = true;
        }
    }
    changed
}

fn section_title(ui: &mut egui::Ui, icon: &str, title: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        ti::paint(ui.painter(), ir, icon, theme::text_dim());
        ui.label(RichText::new(title).size(12.5).strong().color(theme::text()));
    });
}

fn stat_tile(ui: &mut egui::Ui, label: &str, value: &str, accent: Option<Color32>) {
    let dark = theme::is_dark();
    egui::Frame::new()
        .fill(if dark { theme::panel() } else { theme::panel() })
        .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.65)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(9, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(label).size(10.5).color(theme::text_dim()));
            ui.add(
                egui::Label::new(
                    RichText::new(value)
                        .size(12.5)
                        .strong()
                        .color(accent.unwrap_or_else(theme::text)),
                )
                .truncate(),
            );
        });
}

// ------------------------------------------------------------------ Editor implementation

impl Editor {
    /// One line for the button's tooltip, MCP and Output.
    pub fn file_sync_status_text(&self) -> (Color32, String) {
        let fs = &self.file_sync;
        let col = status_color(self.file_sync_ui_status());
        if let (None, Some(p)) = (&fs.att, &self.project) {
            return (
                col,
                format!("{} · opened as a project folder: its files sync with the place", p.name),
            );
        }
        let Some(a) = &fs.att else {
            return (
                col,
                match &fs.error {
                    Some(e) => format!("Not attached · {e}"),
                    None => "Off · no project attached to this place".into(),
                },
            );
        };
        let mut t = format!("{} → {}", a.st.name, a.place_label);
        if let Some(p) = &fs.pending {
            t += &format!(" · {} change(s) wait for your OK", p.lines.len());
        } else if a.deferred.is_some() {
            t += " · files changed during Play (applied at Stop)";
        } else if !fs.commits.is_empty() {
            let conflicts = fs.commits.iter().filter(|c| c.conflict).count();
            t += &if conflicts > 0 {
                format!(" · {conflicts} script conflict(s) with the server")
            } else {
                format!(" · {} script commit(s) in flight", fs.commits.len())
            };
        } else if let Some(e) = &fs.error {
            t += &format!(" · {e}");
        } else {
            t += &match &a.last_sync {
                Some((at, what)) => format!(" · synced ({what}, {})", ago(*at)),
                None => " · in sync".into(),
            };
        }
        (col, t)
    }

    fn file_sync_word(&self) -> String {
        let fs = &self.file_sync;
        if fs.att.is_none() && self.project.is_some() {
            return "Project Folder".into();
        }
        let Some(a) = &fs.att else {
            return if fs.error.is_some() { "Error".into() } else { "Off".into() };
        };
        let conflicts = fs.commits.iter().filter(|c| c.conflict).count();
        if conflicts > 0 {
            return format!("{conflicts} conflict{}", plural(conflicts));
        }
        if let Some(p) = &fs.pending {
            return format!("{} pending", p.lines.len());
        }
        if let Some(q) = &fs.queue {
            return format!("Sending {}/{}", q.sent, q.total);
        }
        if a.deferred.is_some() {
            return "Waiting for Stop".into();
        }
        if !fs.commits.is_empty() {
            return format!("Committing {}", fs.commits.len());
        }
        if fs.error.is_some() {
            return "Error".into();
        }
        "Synced".into()
    }

    fn file_sync_ui_status(&self) -> Status {
        if self.file_sync.att.is_none() && self.project.is_some() {
            return Status::Synced;
        }
        self.file_sync.status()
    }

    fn file_sync_details(&self) -> String {
        let Some(a) = &self.file_sync.att else {
            return self
                .project
                .as_ref()
                .map(|p| p.file.display().to_string())
                .unwrap_or_default();
        };
        let mut t = format!(
            "{}\n→ {}{}",
            a.st.file.display(),
            a.place_label,
            if a.live { " (live Team Create)" } else { "" }
        );
        t += &format!("\n{} instances matched to files", a.st.map.len());
        if let Some((at, what)) = &a.last_sync {
            t += &format!("\nLast sync {}: {what}", ago(*at));
        }
        t += if self.file_sync.settings.two_way {
            "\nTwo-way: edits here write back to disk"
        } else {
            "\nOne-way: disk files → place"
        };
        if a.place_key
            .as_ref()
            .is_some_and(|k| self.file_sync.settings.remembered_for(k).is_some())
        {
            t += "\nAuto-attaches when this place opens";
        }
        t
    }

    fn file_sync_pick(&self) -> Option<std::path::PathBuf> {
        let p = self.file_sync.pick.trim();
        (!p.is_empty())
            .then(|| crate::mcp::project_apply::project_file(std::path::Path::new(p)).ok())
            .flatten()
    }

    fn file_sync_recent(&self, max: usize) -> Vec<std::path::PathBuf> {
        let pick = self.file_sync_pick();
        let mut v: Vec<std::path::PathBuf> = Vec::new();
        for r in self.file_sync.settings.remembered.iter().rev() {
            if v.len() >= max {
                break;
            }
            if Some(&r.project) != pick.as_ref() && !v.contains(&r.project) && r.project.exists() {
                v.push(r.project.clone());
            }
        }
        v
    }

    fn file_sync_trigger_check(&mut self) {
        self.file_sync.pending = None;
        self.file_sync_run(super::plan::Scope::All, false, Some(Reason::Always));
        if self.file_sync.pending.is_none() {
            self.file_sync_log(LogLevel::Info, "the place matches the files", None);
        }
        self.file_sync.tab = Tab::Sync;
    }

    fn file_sync_try_attach(&mut self, path: &std::path::Path) {
        let initial = self.file_sync.settings.initial;
        if let Err(e) = self.file_sync_attach(path, initial) {
            self.file_sync.error = Some(e.clone());
            self.file_sync_log(LogLevel::Error, e, None);
        }
    }

    // ------------------------------------------------------------ Top bar button

    /// Measured width of [`Self::file_sync_top_button`].
    pub fn file_sync_top_button_width(&self, ui: &egui::Ui, compact: bool) -> f32 {
        let waiting = self.file_sync.pending.as_ref().map(|p| p.lines.len()).unwrap_or(0);
        if compact {
            if waiting > 0 {
                let g = ui.painter().layout_no_wrap(
                    waiting.to_string(),
                    FontId::proportional(11.0),
                    theme::text(),
                );
                return 26.0 + g.size().x + 4.0;
            }
            return 24.0;
        }
        let label = if waiting > 0 {
            format!("File Sync {waiting}")
        } else {
            "File Sync".into()
        };
        let galley = ui
            .painter()
            .layout_no_wrap(label, FontId::proportional(13.0), theme::text());
        galley.size().x + 26.0
    }

    /// The top bar's File Sync button (drawn right to left, left of MCP).
    /// Directly toggles/focuses the unified File Sync dock panel (no popover).
    pub fn file_sync_top_button(&mut self, ui: &mut egui::Ui, compact: bool) {
        let open = self.ui.panels_open.contains("File Sync");
        let visible = open
            && ui
                .ctx()
                .cumulative_frame_nr()
                .saturating_sub(self.file_sync.last_panel_frame)
                <= 1;
        let (col, text) = self.file_sync_status_text();
        let waiting = self.file_sync.pending.as_ref().map(|p| p.lines.len()).unwrap_or(0);

        if compact {
            let count_galley = (waiting > 0).then(|| {
                ui.painter().layout_no_wrap(
                    waiting.to_string(),
                    FontId::proportional(11.0),
                    theme::text(),
                )
            });
            let w = count_galley.as_ref().map_or(24.0, |g| 26.0 + g.size().x + 4.0);
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
            let bg = if open {
                theme::active_tab()
            } else if resp.hovered() {
                theme::hover_bg()
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(r, 4.0, bg);
            ui.painter()
                .rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
            let icon_cx = if count_galley.is_some() {
                r.min.x + 12.0
            } else {
                r.center().x
            };
            let icon_r =
                Rect::from_center_size(Pos2::new(icon_cx, r.center().y), Vec2::splat(14.0));
            ti::paint(ui.painter(), icon_r, "folder-code", theme::text());
            ui.painter()
                .circle_filled(Pos2::new(icon_r.max.x + 1.0, r.min.y + 5.0), 3.0, col);
            if let Some(g) = count_galley {
                ui.painter().galley(
                    Pos2::new(r.min.x + 23.0, r.center().y - g.size().y / 2.0),
                    g,
                    theme::text(),
                );
            }
            self.ui_rects.insert("filesync.button", r);
            if resp.on_hover_text(format!("File Sync: {text}")).clicked() {
                self.ui
                    .panel_requests
                    .push((crate::app::Tab::FileSync, Some(!visible)));
            }
            return;
        }

        let label = if waiting > 0 {
            format!("File Sync {waiting}")
        } else {
            "File Sync".into()
        };
        let galley = ui
            .painter()
            .layout_no_wrap(label, FontId::proportional(13.0), theme::text());
        let size = Vec2::new(galley.size().x + 26.0, 24.0);
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let bg = if open {
            theme::active_tab()
        } else if resp.hovered() {
            theme::hover_bg()
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(r, 4.0, bg);
        ui.painter()
            .rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), StrokeKind::Inside);
        ui.painter()
            .circle_filled(Pos2::new(r.min.x + 10.0, r.center().y), 4.0, col);
        ui.painter().galley(
            Pos2::new(r.min.x + 18.0, r.center().y - galley.size().y / 2.0),
            galley,
            theme::text(),
        );
        self.ui_rects.insert("filesync.button", r);
        if resp.on_hover_text(format!("File Sync: {text}")).clicked() {
            self.ui
                .panel_requests
                .push((crate::app::Tab::FileSync, Some(!visible)));
        }
    }

    // ------------------------------------------------------------ Unified dock panel

    pub fn file_sync_panel_ui(&mut self, ui: &mut egui::Ui) {
        self.file_sync.last_panel_frame = ui.ctx().cumulative_frame_nr();
        self.ui_rects.insert("filesync.panel", ui.max_rect());

        ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);

        self.file_sync_header(ui);
        self.file_sync_tab_bar(ui);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt(("filesync_scroll", self.file_sync.tab as u8))
            .stick_to_bottom(self.file_sync.tab == Tab::Log)
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(10, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        match self.file_sync.tab {
                            Tab::Sync => self.file_sync_sync_tab(ui),
                            Tab::Mapping => self.file_sync_mapping_tab(ui),
                            Tab::Settings => self.file_sync_settings_tab(ui),
                            Tab::Log => self.file_sync_log_tab(ui),
                        }
                    });
            });
    }

    fn file_sync_header(&mut self, ui: &mut egui::Ui) {
        let status = self.file_sync_ui_status();
        let col = status_color(status);
        let word = self.file_sync_word();
        let dark = theme::is_dark();
        let attached = self.file_sync.att.is_some();
        let is_project_folder = !attached && self.project.is_some();

        let title = if let Some(a) = &self.file_sync.att {
            a.st.name.clone()
        } else if let Some(p) = &self.project {
            p.name.clone()
        } else {
            "File Sync".into()
        };

        let subtitle = if let Some(a) = &self.file_sync.att {
            let mut parts = Vec::new();
            parts.push(format!("{} inst", a.st.map.len()));
            if self.file_sync.settings.two_way {
                parts.push("Two-Way".into());
            } else {
                parts.push("Files → Place".into());
            }
            if a.live {
                parts.push("Live".into());
            }
            if let Some((at, _)) = &a.last_sync {
                parts.push(ago(*at));
            }
            parts.join(" · ")
        } else if is_project_folder {
            "Opened as folder · Ctrl+S writes files".into()
        } else {
            "Attach a Rojo/Argon project or export this place".into()
        };

        let details = self.file_sync_details();

        let mut do_check = false;
        let mut do_open_folder = false;
        let mut do_detach = false;
        let mut do_detach_forget = false;
        let mut do_open_project_cfg = false;
        let mut do_open_export = false;
        let mut do_retry = false;
        let mut do_clear_err = false;

        egui::Frame::NONE
            .fill(if dark { theme::panel_dark() } else { theme::faint_bg() })
            .inner_margin(Margin::symmetric(10, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    // Icon badge
                    let (badge, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                    let badge_col = if status == Status::Off {
                        theme::text_dim()
                    } else {
                        col
                    };
                    ui.painter().rect_filled(
                        badge,
                        CornerRadius::same(7),
                        badge_col.gamma_multiply(if dark { 0.16 } else { 0.12 }),
                    );
                    ti::paint(
                        ui.painter(),
                        badge.shrink(6.0),
                        if is_project_folder { "folder-symlink" } else { "folder-code" },
                        badge_col,
                    );

                    // Action buttons on right first so title/subtitle truncate cleanly
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;

                        if attached {
                            let more = icon_btn(ui, "dots-vertical", "More actions", None);
                            egui::Popup::menu(&more).show(|ui| {
                                if ui
                                    .button("Project config (rustudio.toml)…")
                                    .clicked()
                                {
                                    do_open_project_cfg = true;
                                }
                                if ui
                                    .button("Save copy as project folder…")
                                    .clicked()
                                {
                                    do_open_export = true;
                                }
                                ui.separator();
                                if ui
                                    .button("Detach and forget")
                                    .on_hover_text(
                                        "Detach and stop auto-attaching this project when this place opens",
                                    )
                                    .clicked()
                                {
                                    do_detach_forget = true;
                                }
                            });
                            if icon_btn(
                                ui,
                                "unlink",
                                "Detach project (place keeps its current contents)",
                                None,
                            )
                            .clicked()
                            {
                                do_detach = true;
                            }
                            if icon_btn(ui, "folder-open", "Open project folder", None).clicked() {
                                do_open_folder = true;
                            }
                            if icon_btn(
                                ui,
                                "refresh",
                                "Check for differences between disk files and place",
                                None,
                            )
                            .clicked()
                            {
                                do_check = true;
                            }
                        } else if is_project_folder {
                            if icon_btn(
                                ui,
                                "folder-plus",
                                "Save copy as project folder…",
                                None,
                            )
                            .clicked()
                            {
                                do_open_export = true;
                            }
                            if icon_btn(
                                ui,
                                "adjustments-horizontal",
                                "Project config (rustudio.toml)",
                                None,
                            )
                            .clicked()
                            {
                                do_open_project_cfg = true;
                            }
                            if icon_btn(ui, "folder-open", "Open project folder", None).clicked() {
                                do_open_folder = true;
                            }
                        } else if icon_btn(
                            ui,
                            "folder-plus",
                            "Save this place as a new project folder…",
                            None,
                        )
                        .clicked()
                        {
                            do_open_export = true;
                        }

                        // Title + status pill + subtitle
                        ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 2.0);
                            let pill_w = ui
                                .painter()
                                .layout_no_wrap(word.clone(), FontId::proportional(10.5), col)
                                .size()
                                .x
                                + 28.0;
                            let name_max_w = (ui.available_width() - pill_w - 6.0).max(40.0);
                            ui.horizontal(|ui| {
                                let name_resp = ui.add_sized(
                                    Vec2::new(
                                        ui.painter()
                                            .layout_no_wrap(
                                                title.clone(),
                                                FontId::proportional(13.0),
                                                theme::text(),
                                            )
                                            .size()
                                            .x
                                            .min(name_max_w),
                                        18.0,
                                    ),
                                    egui::Label::new(
                                        RichText::new(&title)
                                            .size(13.0)
                                            .strong()
                                            .color(theme::text()),
                                    )
                                    .truncate(),
                                );
                                if !details.is_empty() {
                                    name_resp.on_hover_text(&details);
                                }
                                status_pill(ui, &word, col);
                            });
                            let sub_resp = ui.add(
                                egui::Label::new(
                                    RichText::new(&subtitle)
                                        .size(11.0)
                                        .color(theme::text_dim()),
                                )
                                .truncate(),
                            );
                            if !details.is_empty() {
                                sub_resp.on_hover_text(&details);
                            }
                        });
                    });
                });

                // Live batch progress bar
                if let Some(q) = &self.file_sync.queue {
                    ui.add_space(7.0);
                    let frac = (q.sent as f32 / q.total.max(1) as f32).clamp(0.0, 1.0);
                    let (bar, _) =
                        ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
                    ui.painter()
                        .rect_filled(bar, CornerRadius::same(2), theme::divider());
                    let fill =
                        Rect::from_min_size(bar.min, Vec2::new(bar.width() * frac, bar.height()));
                    ui.painter()
                        .rect_filled(fill, CornerRadius::same(2), theme::accent());
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new(format!(
                            "Sending {} of {} instances to Team Create…",
                            q.sent, q.total
                        ))
                        .size(11.0)
                        .color(theme::text_dim()),
                    );
                }

                // Error banner
                if let Some(err) = self.file_sync.error.clone() {
                    ui.add_space(7.0);
                    tinted_card(ui, theme::error(), |ui| {
                        ui.horizontal_top(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                            ti::paint(ui.painter(), ir, "alert-triangle", theme::error());
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 5.0;
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&err).size(11.5).color(theme::error()),
                                    )
                                    .wrap(),
                                );
                                ui.horizontal(|ui| {
                                    if attached && secondary_btn(ui, "Retry").clicked() {
                                        do_retry = true;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Dismiss")
                                                    .size(11.5)
                                                    .color(theme::text_dim()),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        do_clear_err = true;
                                    }
                                });
                            });
                        });
                    });
                }
            });

        // Bottom hairline divider
        let (sep, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(sep, 0.0, theme::divider());

        if do_check {
            self.file_sync_trigger_check();
        }
        if do_open_folder {
            if let Some(dir) = self
                .file_sync
                .att
                .as_ref()
                .map(|a| a.st.root.clone())
                .or_else(|| self.project.as_ref().map(|p| p.root.clone()))
            {
                open_in_file_manager(&dir);
            }
        }
        if do_detach {
            self.file_sync_detach(false);
        }
        if do_detach_forget {
            self.file_sync_detach(true);
        }
        if do_open_project_cfg {
            self.open_settings_dialog();
        }
        if do_open_export {
            if attached || is_project_folder {
                self.open_export_dialog();
            } else {
                self.open_export_dialog_attach();
            }
        }
        if do_retry {
            self.file_sync.error = None;
            self.file_sync_run(super::plan::Scope::All, false, None);
        }
        if do_clear_err {
            self.file_sync.error = None;
        }
    }

    fn file_sync_tab_bar(&mut self, ui: &mut egui::Ui) {
        let dark = theme::is_dark();
        let pending_n = self.file_sync.pending.as_ref().map(|p| p.lines.len()).unwrap_or(0);
        let conflict_n = self.file_sync.commits.iter().filter(|c| c.conflict).count();
        let sync_badge = pending_n + conflict_n;
        let map_count = self
            .file_sync
            .att
            .as_ref()
            .map(|a| a.mappings.len())
            .or_else(|| self.project.as_ref().map(|p| p.mapped.len()))
            .unwrap_or(0);
        let has_log_err = self
            .file_sync
            .log
            .iter()
            .any(|e| e.level == LogLevel::Error || e.ok == Some(false));

        let tabs = [
            (Tab::Sync, "Sync", "git-compare"),
            (Tab::Mapping, "Mapping", "list-tree"),
            (Tab::Settings, "Settings", "settings"),
            (Tab::Log, "Log", "terminal"),
        ];

        let mut active_tab = self.file_sync.tab;
        egui::Frame::NONE
            .fill(if dark { theme::panel_dark() } else { theme::faint_bg() })
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                let total_w = ui.available_width();
                let show_icons = total_w >= 310.0;
                let h = 26.0;
                let (track, _) = ui.allocate_exact_size(Vec2::new(total_w, h), Sense::hover());
                ui.painter().rect_filled(
                    track,
                    CornerRadius::same(7),
                    if dark { theme::bg() } else { theme::panel_alt() },
                );
                ui.painter().rect_stroke(
                    track,
                    CornerRadius::same(7),
                    Stroke::new(1.0, theme::divider().gamma_multiply(0.75)),
                    StrokeKind::Inside,
                );

                let inner = track.shrink(2.0);
                let seg_w = inner.width() / tabs.len() as f32;
                let font_sz = if total_w < 260.0 { 11.0 } else { 12.0 };

                for (idx, (t, label, icon)) in tabs.into_iter().enumerate() {
                    let seg = Rect::from_min_size(
                        Pos2::new(inner.min.x + seg_w * idx as f32, inner.min.y),
                        Vec2::new(seg_w, inner.height()),
                    );
                    let resp = ui.interact(seg, egui::Id::new(("fs_nav_tab", t as u8)), Sense::click());
                    let on = active_tab == t;
                    if on {
                        ui.painter().rect_filled(
                            seg,
                            CornerRadius::same(5),
                            if dark { theme::panel_alt() } else { theme::panel() },
                        );
                        ui.painter().rect_stroke(
                            seg,
                            CornerRadius::same(5),
                            Stroke::new(1.0, theme::divider()),
                            StrokeKind::Inside,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            seg,
                            CornerRadius::same(5),
                            theme::hover_bg().gamma_multiply(0.65),
                        );
                    }

                    let col = if on || resp.hovered() {
                        theme::text()
                    } else {
                        theme::text_dim()
                    };
                    let badge_text = match t {
                        Tab::Sync if sync_badge > 0 => Some((
                            sync_badge.to_string(),
                            if conflict_n > 0 { theme::error() } else { theme::warn() },
                        )),
                        Tab::Mapping if map_count > 0 && total_w >= 330.0 => {
                            Some((map_count.to_string(), theme::text_dim()))
                        }
                        _ => None,
                    };

                    let label_g = ui.painter().layout_no_wrap(
                        label.to_string(),
                        FontId::proportional(font_sz),
                        col,
                    );
                    let icon_w = if show_icons { 16.0 } else { 0.0 };
                    let badge_g = badge_text.as_ref().map(|(s, c)| {
                        (
                            ui.painter().layout_no_wrap(
                                s.clone(),
                                FontId::proportional(10.0),
                                *c,
                            ),
                            *c,
                        )
                    });
                    let badge_w = badge_g.as_ref().map_or(0.0, |(g, _)| g.size().x + 12.0);
                    let dot_w = if t == Tab::Log && has_log_err { 9.0 } else { 0.0 };
                    let content_w = icon_w + label_g.size().x + badge_w + dot_w;
                    let mut cx = (seg.center().x - content_w * 0.5).max(seg.min.x + 4.0);
                    let p = ui.painter_at(seg);

                    if show_icons {
                        let ir = Rect::from_center_size(
                            Pos2::new(cx + 6.0, seg.center().y),
                            Vec2::splat(13.0),
                        );
                        ti::paint(
                            &p,
                            ir,
                            icon,
                            if on { theme::accent() } else { col },
                        );
                        cx += icon_w;
                    }
                    p.galley(
                        Pos2::new(cx, seg.center().y - label_g.size().y * 0.5),
                        label_g,
                        col,
                    );
                    cx += content_w - icon_w - badge_w - dot_w;

                    if let Some((bg, bc)) = badge_g {
                        let pill_r = Rect::from_center_size(
                            Pos2::new(cx + 4.0 + (bg.size().x + 8.0) * 0.5, seg.center().y),
                            Vec2::new(bg.size().x + 8.0, 14.0),
                        );
                        p.rect_filled(pill_r, CornerRadius::same(7), bc.gamma_multiply(0.20));
                        p.galley(
                            Pos2::new(
                                pill_r.center().x - bg.size().x * 0.5,
                                pill_r.center().y - bg.size().y * 0.5,
                            ),
                            bg,
                            bc,
                        );
                    } else if t == Tab::Log && has_log_err {
                        p.circle_filled(Pos2::new(cx + 6.0, seg.center().y), 3.0, theme::error());
                    }

                    if resp.clicked() {
                        active_tab = t;
                    }
                }
            });

        let (sep, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(sep, 0.0, theme::divider());
        self.file_sync.tab = active_tab;
    }

    // ------------------------------------------------------------ Sync tab

    fn file_sync_sync_tab(&mut self, ui: &mut egui::Ui) {
        if self.project_export.is_some() {
            self.file_sync_export_inline_ui(ui);
            return;
        }

        if self.file_sync.att.is_none() {
            if self.project.is_some() {
                self.file_sync_project_folder_overview(ui);
            } else {
                self.file_sync_attach_view(ui);
            }
            return;
        }

        let has_conflicts = self.file_sync.commits.iter().any(|c| c.conflict);
        if has_conflicts {
            self.file_sync_conflict_cards(ui);
            ui.add_space(4.0);
        }

        if self.file_sync.pending.is_some() {
            self.file_sync_pending_view(ui);
        } else if !has_conflicts {
            self.file_sync_synced_overview(ui);
        }
    }

    fn file_sync_project_folder_overview(&mut self, ui: &mut egui::Ui) {
        let Some((name, root, synced_count, sourcemap_on, mapped_count)) = self.project.as_ref().map(|p| {
            (
                p.name.clone(),
                p.root.clone(),
                p.map.len(),
                p.config.sourcemap,
                p.mapped.len(),
            )
        }) else {
            return;
        };

        tinted_card(ui, GREEN, |ui| {
            ui.horizontal_top(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                ti::paint(ui.painter(), ir, "circle-check", GREEN);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new("Project Folder Mode Active")
                            .size(13.0)
                            .strong()
                            .color(theme::text()),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "This place was opened directly from its project folder. Disk files are the source of truth, edits sync both ways, and Ctrl+S writes non-synced place data.",
                            )
                            .size(11.5)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                });
            });
        });

        ui.add_space(4.0);

        card(ui, |ui| {
            section_title(ui, "folder-symlink", &name);
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                stat_tile(&mut cols[0], "Synced Instances", &synced_count.to_string(), None);
                stat_tile(&mut cols[1], "Mapped Paths", &mapped_count.to_string(), None);
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                stat_tile(
                    &mut cols[0],
                    "Sync Mode",
                    "Two-Way (Direct)",
                    Some(GREEN),
                );
                stat_tile(
                    &mut cols[1],
                    "Sourcemap",
                    if sourcemap_on { "Auto-updating" } else { "Off" },
                    None,
                );
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if icon_chip_btn(ui, "folder-open", "Open Folder").clicked() {
                    open_in_file_manager(&root);
                }
                if icon_chip_btn(ui, "adjustments-horizontal", "Project Config").clicked() {
                    self.open_settings_dialog();
                }
                if icon_chip_btn(ui, "folder-plus", "Export Copy…").clicked() {
                    self.open_export_dialog();
                }
            });
        });
    }

    fn file_sync_synced_overview(&mut self, ui: &mut egui::Ui) {
        let Some((
            name,
            root,
            live,
            present,
            total_map,
            tracked,
            last_sync,
            deferred,
            commits_in_flight,
        )) = self.file_sync.att.as_ref().map(|a| {
            (
                a.st.name.clone(),
                a.st.root.clone(),
                a.live,
                a.mappings.iter().filter(|m| m.has).count(),
                a.mappings.len(),
                a.st.map.len(),
                a.last_sync.as_ref().map(|(at, what)| (ago(*at), what.clone())),
                a.deferred.is_some(),
                self.file_sync.commits.iter().filter(|c| !c.conflict).count(),
            )
        }) else {
            return;
        };

        let two_way = self.file_sync.settings.two_way;

        // Status hero card
        let (hero_col, hero_icon, hero_title, hero_sub) = if commits_in_flight > 0 {
            (
                theme::warn(),
                "cloud",
                format!("Committing {commits_in_flight} script{}…", plural(commits_in_flight)),
                "Waiting for the Team Create server to confirm draft commits.".to_string(),
            )
        } else if deferred {
            (
                theme::warn(),
                "clock",
                "Waiting for Play to stop".to_string(),
                "Disk changes detected during Play will apply automatically on Stop.".to_string(),
            )
        } else {
            (
                GREEN,
                "circle-check",
                "Everything is in sync".to_string(),
                format!("Watching {name} for file changes automatically."),
            )
        };

        tinted_card(ui, hero_col, |ui| {
            ui.horizontal_top(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                ti::paint(ui.painter(), ir, hero_icon, hero_col);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(hero_title).size(13.0).strong().color(theme::text()));
                    ui.add(
                        egui::Label::new(
                            RichText::new(hero_sub).size(11.5).color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                });
            });
        });

        ui.add_space(4.0);

        // Metrics + Quick actions card
        let mut do_check = false;
        let mut do_project_cfg = false;
        let mut do_export = false;
        card(ui, |ui| {
            ui.columns(2, |cols| {
                stat_tile(
                    &mut cols[0],
                    "Mapped Paths",
                    &format!("{present} / {total_map} in place"),
                    None,
                );
                stat_tile(&mut cols[1], "Tracked Instances", &tracked.to_string(), None);
            });
            ui.add_space(6.0);
            ui.columns(2, |cols| {
                stat_tile(
                    &mut cols[0],
                    "Direction",
                    if two_way { "Two-Way" } else { "Files → Place" },
                    Some(if two_way { theme::accent() } else { theme::text() }),
                );
                stat_tile(
                    &mut cols[1],
                    if live { "Target (Live)" } else { "Last Sync" },
                    &match &last_sync {
                        Some((when, _)) => when.clone(),
                        None => if live { "Team Create".into() } else { "At attach".into() },
                    },
                    if live { Some(LIVE) } else { None },
                );
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if icon_chip_btn(ui, "refresh", "Check Changes").clicked() {
                    do_check = true;
                }
                if icon_chip_btn(ui, "folder-open", "Open Folder").clicked() {
                    open_in_file_manager(&root);
                }
                if icon_chip_btn(ui, "adjustments-horizontal", "Project Config").clicked() {
                    do_project_cfg = true;
                }
                if icon_chip_btn(ui, "folder-plus", "Export Copy").clicked() {
                    do_export = true;
                }
            });
        });

        // Recent activity mini-feed
        let recent_logs: Vec<(String, String, Option<String>, LogLevel, Option<bool>)> = self
            .file_sync
            .log
            .iter()
            .rev()
            .filter(|e| e.level <= self.file_sync.settings.log_level)
            .take(5)
            .map(|e| (e.at.clone(), e.text.clone(), e.status.clone(), e.level, e.ok))
            .collect();

        if !recent_logs.is_empty() {
            ui.add_space(4.0);
            let mut open_log = false;
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    section_title(ui, "activity", "Recent Activity");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("View log →")
                                        .size(11.5)
                                        .color(theme::accent()),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            open_log = true;
                        }
                    });
                });
                ui.add_space(6.0);
                for (i, (at, text, status, level, ok)) in recent_logs.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(4.0);
                    }
                    let dot_col = match (*level, *ok) {
                        (LogLevel::Error, _) | (_, Some(false)) => theme::error(),
                        (LogLevel::Warn, _) => theme::warn(),
                        (LogLevel::Verbose, _) => theme::text_dim(),
                        _ => GREEN,
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                        ui.painter().circle_filled(dr.center(), 2.8, dot_col);
                        ui.label(
                            RichText::new(at)
                                .monospace()
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(st) = status {
                                ui.label(
                                    RichText::new(st)
                                        .size(10.5)
                                        .color(if *ok == Some(false) {
                                            theme::error()
                                        } else {
                                            theme::text_dim()
                                        }),
                                );
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(text).size(11.5).color(theme::text()),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(text);
                            });
                        });
                    });
                }
            });
            if open_log {
                self.file_sync.tab = Tab::Log;
            }
        }

        if do_check {
            self.file_sync_trigger_check();
        }
        if do_project_cfg {
            self.open_settings_dialog();
        }
        if do_export {
            self.open_export_dialog();
        }
    }

    fn file_sync_conflict_cards(&mut self, ui: &mut egui::Ui) {
        let conflicts: Vec<(rbx_dom_weak::types::Ref, String)> = self
            .file_sync
            .commits
            .iter()
            .filter(|c| c.conflict)
            .map(|c| (c.r, c.path.clone()))
            .collect();
        let mut action = None;
        for (r, path) in conflicts {
            let class = self
                .game
                .doc
                .class_of(r)
                .map(|c| c.to_string())
                .unwrap_or_default();
            tinted_card(ui, theme::error(), |ui| {
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    crate::icons::paint_class_icon(ui.painter(), ir, &class);
                    ui.label(
                        RichText::new(leaf(&path))
                            .size(12.5)
                            .strong()
                            .color(theme::text()),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        stat_pill(ui, "CONFLICT", theme::error());
                    });
                });
                ui.add_space(3.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{path} was modified on the Team Create server since your last sync."
                        ))
                        .size(11.5)
                        .color(theme::text_dim()),
                    )
                    .wrap(),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if primary_btn(ui, "Use File Version", theme::error(), false).clicked() {
                        action = Some((r, true));
                    }
                    if secondary_btn(ui, "Keep Server").clicked() {
                        action = Some((r, false));
                    }
                });
            });
            ui.add_space(4.0);
        }
        match action {
            Some((r, true)) => self.file_sync_replace_conflict(r),
            Some((r, false)) => self.file_sync_keep_server(r),
            None => {}
        }
    }

    fn file_sync_pending_view(&mut self, ui: &mut egui::Ui) {
        let live = self.file_sync.att.as_ref().is_some_and(|a| a.live);
        let Some((reason_text, counts, lines)) = self.file_sync.pending.as_ref().map(|p| {
            let lines: Vec<Line> = p
                .lines
                .iter()
                .map(|l| Line {
                    kind: l.kind,
                    path: l.path.clone(),
                    class: l.class.clone(),
                    prop: l.prop.clone(),
                    file: l.file.clone(),
                    old: l.old.clone(),
                    new: l.new.clone(),
                    instances: l.instances,
                })
                .collect();
            (
                p.reason.text(p.lines.len(), self.file_sync.settings.threshold),
                p.counts,
                lines,
            )
        }) else {
            return;
        };

        let mut apply = false;
        let mut skip = false;
        let script_paths: Vec<String> = lines
            .iter()
            .filter(|l| l.prop.as_deref() == Some("Source"))
            .map(|l| l.path.clone())
            .collect();
        let all_expanded = !script_paths.is_empty()
            && script_paths
                .iter()
                .all(|p| self.file_sync.unfolded.contains(p));
        let mut toggle_all_diffs = false;

        // Pending action banner card
        let banner_col = if live { LIVE } else { theme::warn() };
        tinted_card(ui, banner_col, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} Pending Change{}",
                        lines.len(),
                        plural(lines.len())
                    ))
                    .size(13.0)
                    .strong()
                    .color(theme::text()),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if counts.2 > 0 {
                        stat_pill(ui, &format!("-{}", counts.2), DEL);
                    }
                    if counts.1 > 0 {
                        stat_pill(ui, &format!("~{}", counts.1), MOD);
                    }
                    if counts.0 > 0 {
                        stat_pill(ui, &format!("+{}", counts.0), ADD);
                    }
                });
            });
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(&reason_text)
                        .size(11.5)
                        .color(theme::text_dim()),
                )
                .wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let apply_label = if live { "Apply to Live Place" } else { "Apply Changes" };
                let apply_btn = primary_btn(
                    ui,
                    apply_label,
                    if live { LIVE } else { theme::accent() },
                    false,
                );
                let apply_btn = if live {
                    apply_btn.on_hover_text(
                        "Applies to the live Team Create place: every collaborator receives these changes",
                    )
                } else {
                    apply_btn
                };
                if apply_btn.clicked() {
                    apply = true;
                }
                if secondary_btn(ui, "Skip")
                    .on_hover_text("Keep the place's version until these files change again")
                    .clicked()
                {
                    skip = true;
                }
                if script_paths.len() > 1 {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(if all_expanded {
                                        "Collapse diffs"
                                    } else {
                                        "Expand diffs"
                                    })
                                    .size(11.0)
                                    .color(theme::text_dim()),
                                )
                                .frame(false),
                            )
                            .clicked()
                        {
                            toggle_all_diffs = true;
                        }
                    });
                }
            });
        });

        ui.add_space(4.0);

        // Changes list card
        let mut toggle = None;
        let mut select = None;
        let mut budget = self.file_sync.settings.diff_lines;

        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for l in &lines {
                let script = l.prop.as_deref() == Some("Source");
                let open = script && (self.file_sync.unfolded.contains(&l.path) || lines.len() == 1);
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
                let painter = ui.painter_at(rect);
                if resp.hovered() {
                    painter.rect_filled(rect, CornerRadius::same(5), theme::hover_bg());
                }

                let x0 = rect.min.x + 4.0;
                if script {
                    let tri = Rect::from_center_size(
                        Pos2::new(x0 + 6.0, rect.center().y),
                        Vec2::splat(12.0),
                    );
                    ti::paint(
                        &painter,
                        tri,
                        if open { "chevron-down" } else { "chevron-right" },
                        theme::text_dim(),
                    );
                }

                // Letter badge pill
                let (ch, col) = letter(l.kind);
                let badge_r = Rect::from_center_size(
                    Pos2::new(x0 + 23.0, rect.center().y),
                    Vec2::new(16.0, 16.0),
                );
                painter.rect_filled(badge_r, CornerRadius::same(4), col.gamma_multiply(0.18));
                painter.text(
                    badge_r.center(),
                    egui::Align2::CENTER_CENTER,
                    ch,
                    FontId::new(10.5, FontFamily::Name("mono-bold".into())),
                    col,
                );

                // Class icon
                crate::icons::paint_class_icon(
                    &painter,
                    Rect::from_center_size(
                        Pos2::new(x0 + 42.0, rect.center().y),
                        Vec2::splat(16.0),
                    ),
                    &l.class,
                );

                // Right-side diff stat or child count
                let mut right = rect.max.x - 6.0;
                if let (true, Some(old), Some(new)) = (script, &l.old, &l.new) {
                    let (plus, minus) = diff::stat(&diff::diff(old, new, 0));
                    let r = painter.text(
                        Pos2::new(right, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        format!("−{minus}"),
                        FontId::monospace(11.0),
                        DEL,
                    );
                    right = r.min.x - 4.0;
                    let r2 = painter.text(
                        Pos2::new(right, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        format!("+{plus}"),
                        FontId::monospace(11.0),
                        ADD,
                    );
                    right = r2.min.x - 8.0;
                } else if l.instances > 1 {
                    let r = painter.text(
                        Pos2::new(right, rect.center().y),
                        egui::Align2::RIGHT_CENTER,
                        format!("+{} inside", l.instances - 1),
                        FontId::proportional(11.0),
                        theme::text_dim(),
                    );
                    right = r.min.x - 8.0;
                }

                // Instance name + optional parent path
                let mut name = leaf(&l.path).to_string();
                if let Some(prop) = l.prop.as_ref().filter(|p| *p != "Source") {
                    name += &format!(".{prop}");
                }
                let name_clip = Rect::from_min_max(
                    Pos2::new(x0 + 54.0, rect.min.y),
                    Pos2::new(right.max(x0 + 70.0), rect.max.y),
                );
                let name_col = if l.kind == "delete unknown" || l.kind == "delete" {
                    theme::text_dim()
                } else {
                    theme::text()
                };
                let name_end = ui
                    .painter_at(name_clip)
                    .text(
                        Pos2::new(name_clip.min.x, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        &name,
                        FontId::proportional(12.5),
                        name_col,
                    )
                    .max
                    .x;
                if let Some(parent) = parent_path(&l.path) {
                    if name_end + 10.0 < name_clip.max.x - 24.0 {
                        let p_clip = Rect::from_min_max(
                            Pos2::new(name_end + 6.0, rect.min.y),
                            name_clip.max,
                        );
                        ui.painter_at(p_clip).text(
                            Pos2::new(p_clip.min.x, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            parent,
                            FontId::proportional(11.0),
                            theme::text_dim(),
                        );
                    }
                }

                let file = l
                    .file
                    .as_ref()
                    .and_then(|f| self.file_sync.att.as_ref().map(|a| a.rel(f)));
                let what = match l.kind {
                    "create" => "added",
                    "set" => "changed",
                    "replace" => "replaced",
                    "delete unknown" => "deleted: no file describes it",
                    _ => "deleted: its file is gone",
                };
                let tip = format!(
                    "{} ({}) {what}{}",
                    l.path,
                    l.class,
                    file.map(|f| format!("\n{f}")).unwrap_or_default()
                );
                let resp = resp.on_hover_text(tip);
                if resp.clicked() {
                    if script {
                        toggle = Some(l.path.clone());
                    } else {
                        select = Some(l.path.clone());
                    }
                }

                // Inline script diff block
                if open {
                    let (Some(old), Some(new)) = (&l.old, &l.new) else {
                        continue;
                    };
                    ui.add_space(2.0);
                    egui::Frame::new()
                        .fill(theme::bg())
                        .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(5))
                        .inner_margin(Margin::symmetric(0, 4))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for r in diff::diff(old, new, 3) {
                                if budget == 0 {
                                    break;
                                }
                                budget -= 1;
                                let (t, fg, bg, bar_col) = match r {
                                    Row::Same(t) => (
                                        format!("  {t}"),
                                        theme::text_dim(),
                                        Color32::TRANSPARENT,
                                        Color32::TRANSPARENT,
                                    ),
                                    Row::Add(t) => (format!("+ {t}"), ADD, ADD_BG, ADD),
                                    Row::Del(t) => (format!("- {t}"), DEL, DEL_BG, DEL),
                                    Row::Fold(k) => (
                                        format!("  ⋯ {k} unchanged"),
                                        theme::text_dim(),
                                        Color32::TRANSPARENT,
                                        Color32::TRANSPARENT,
                                    ),
                                };
                                let (dr, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 16.0),
                                    Sense::hover(),
                                );
                                let dp = ui.painter_at(dr);
                                if bg != Color32::TRANSPARENT {
                                    dp.rect_filled(dr, 0.0, bg);
                                }
                                if bar_col != Color32::TRANSPARENT {
                                    dp.rect_filled(
                                        Rect::from_min_size(dr.min, Vec2::new(2.5, dr.height())),
                                        0.0,
                                        bar_col,
                                    );
                                }
                                dp.text(
                                    Pos2::new(dr.min.x + 8.0, dr.center().y),
                                    egui::Align2::LEFT_CENTER,
                                    t.replace('\t', "    "),
                                    FontId::monospace(11.0),
                                    fg,
                                );
                            }
                        });
                    ui.add_space(4.0);
                }
            }
        });

        if toggle_all_diffs {
            if all_expanded {
                for p in script_paths {
                    self.file_sync.unfolded.remove(&p);
                }
            } else {
                for p in script_paths {
                    self.file_sync.unfolded.insert(p);
                }
            }
        }
        if let Some(p) = toggle {
            if !self.file_sync.unfolded.remove(&p) {
                self.file_sync.unfolded.insert(p);
            }
        }
        if let Some(p) = select {
            if let Ok(r) = crate::mcp::tree::resolve(&self.game.doc, &p) {
                self.select(vec![r]);
            }
        }
        if apply {
            self.file_sync_answer(true);
        } else if skip {
            self.file_sync_answer(false);
        }
    }

    /// Not attached: modern Attach Project card, Recent Projects card, and Create New Project card.
    fn file_sync_attach_view(&mut self, ui: &mut egui::Ui) {
        let mut browse = false;
        let mut do_attach: Option<std::path::PathBuf> = None;
        let mut open_export = false;
        let blocked = self.file_sync_blocked();
        let dark = theme::is_dark();

        let resolved_pick = self.file_sync_pick();
        let pick_nonempty = !self.file_sync.pick.trim().is_empty();
        let pick_invalid = pick_nonempty && resolved_pick.is_none();

        if let Some(why) = blocked {
            tinted_card(ui, theme::warn(), |ui| {
                ui.horizontal_top(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    ti::paint(ui.painter(), ir, "info-circle", theme::warn());
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Can't attach right now: {why}"))
                                .size(11.5)
                                .color(theme::warn()),
                        )
                        .wrap(),
                    );
                });
            });
            ui.add_space(4.0);
        }

        // Attach Project card
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            section_title(ui, "link", "Attach Project Folder");
            ui.add(
                egui::Label::new(
                    RichText::new(
                        "Link a Rojo or Argon project folder so disk edits sync directly into this place.",
                    )
                    .size(11.5)
                    .color(theme::text_dim()),
                )
                .wrap(),
            );

            // Path input + Browse
            ui.horizontal(|ui| {
                let browse_w = 74.0;
                let field_w = (ui.available_width() - browse_w - 6.0).max(80.0);
                let mut field = egui::TextEdit::singleline(&mut self.file_sync.pick)
                    .hint_text("Path to default.project.json or folder…")
                    .desired_width(field_w);
                if pick_invalid {
                    field = field.text_color(theme::warn());
                }
                ui.add(field);
                if ui
                    .add(
                        egui::Button::new(RichText::new("Browse…").size(12.0).color(theme::text()))
                            .fill(if dark { theme::panel_alt() } else { theme::panel() })
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .corner_radius(CornerRadius::same(5))
                            .min_size(Vec2::new(browse_w, 24.0)),
                    )
                    .clicked()
                {
                    browse = true;
                }
            });

            if pick_invalid {
                ui.label(
                    RichText::new("No *.project.json found at that path.")
                        .size(11.0)
                        .color(theme::warn()),
                );
            }

            // On Attach segmented control
            ui.label(RichText::new("On Attach").size(11.5).strong().color(theme::text_dim()));
            let mut initial = self.file_sync.settings.initial;
            if segmented_choice(
                ui,
                "fs_attach_mode",
                &mut initial,
                &[
                    (Initial::Preview, "Show diff"),
                    (Initial::Files, "Files win"),
                    (Initial::Place, "Place wins"),
                ],
            ) {
                self.file_sync.settings.initial = initial;
                self.file_sync.save_settings();
            }
            ui.add(
                egui::Label::new(
                    RichText::new(initial.hint())
                        .size(11.0)
                        .color(theme::text_dim()),
                )
                .wrap(),
            );

            // Remember for this place toggle
            let has_key = self.file_sync_place_key().is_some();
            ui.add_enabled_ui(has_key, |ui| {
                let mut remember = self.file_sync.remember;
                toggle_setting(
                    ui,
                    "Remember for this place",
                    if has_key {
                        "Auto-attach when this place opens again"
                    } else {
                        "Save the place first to remember its project"
                    },
                    &mut remember,
                );
                self.file_sync.remember = remember;
            });

            // Attach primary button
            let can_attach = blocked.is_none() && resolved_pick.is_some();
            let btn_label = match &resolved_pick {
                Some(p) => format!("Attach {}", project_label(p)),
                None => "Select a project to attach".into(),
            };
            ui.add_enabled_ui(can_attach, |ui| {
                if primary_btn(ui, &btn_label, theme::accent(), true).clicked() {
                    do_attach = resolved_pick.clone();
                }
            });
        });

        // Recent projects card
        let recent = self.file_sync_recent(5);
        if !recent.is_empty() {
            ui.add_space(4.0);
            card(ui, |ui| {
                section_title(ui, "history", "Recent Projects");
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                for p in &recent {
                    let name = project_label(p);
                    let path_str = p.display().to_string();
                    let (r, resp) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), 34.0),
                        if blocked.is_none() { Sense::click() } else { Sense::hover() },
                    );
                    let painter = ui.painter_at(r);
                    if resp.hovered() && blocked.is_none() {
                        painter.rect_filled(r, CornerRadius::same(6), theme::hover_bg());
                    }
                    let ir = Rect::from_center_size(
                        Pos2::new(r.min.x + 14.0, r.center().y),
                        Vec2::splat(16.0),
                    );
                    ti::paint(&painter, ir, "folder-code", theme::accent());

                    let action_w = 50.0;
                    let text_clip = Rect::from_min_max(
                        Pos2::new(r.min.x + 28.0, r.min.y),
                        Pos2::new((r.max.x - action_w - 6.0).max(r.min.x + 40.0), r.max.y),
                    );
                    let tp = ui.painter_at(text_clip);
                    tp.text(
                        Pos2::new(text_clip.min.x, r.min.y + 10.0),
                        egui::Align2::LEFT_CENTER,
                        &name,
                        FontId::proportional(12.5),
                        theme::text(),
                    );
                    tp.text(
                        Pos2::new(text_clip.min.x, r.min.y + 24.0),
                        egui::Align2::LEFT_CENTER,
                        &path_str,
                        FontId::monospace(10.5),
                        theme::text_dim(),
                    );
                    painter.text(
                        Pos2::new(r.max.x - 8.0, r.center().y),
                        egui::Align2::RIGHT_CENTER,
                        "Attach",
                        FontId::proportional(11.5),
                        if resp.hovered() && blocked.is_none() {
                            theme::accent()
                        } else {
                            theme::text_dim()
                        },
                    );
                    if resp
                        .on_hover_text(format!("Attach {path_str}"))
                        .clicked()
                        && blocked.is_none()
                    {
                        do_attach = Some(p.clone());
                    }
                }
            });
        }

        // Create / Export New Project card
        ui.add_space(4.0);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    section_title(ui, "folder-plus", "Start a New Project Folder");
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Export this place's scripts into a new Rojo / Argon folder and attach it automatically.",
                            )
                            .size(11.5)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                });
            });
            ui.add_space(8.0);
            ui.add_enabled_ui(blocked.is_none(), |ui| {
                if icon_chip_btn(ui, "folder-plus", "Save as Project Folder…").clicked() {
                    open_export = true;
                }
            });
        });

        if let Some(p) = do_attach {
            self.file_sync.pick = p.display().to_string();
            self.file_sync_try_attach(&p);
        }
        if open_export {
            self.open_export_dialog_attach();
        }
        if browse {
            use crate::file_dialog::{Kind, Purpose};
            let mut d = rfd::AsyncFileDialog::new().add_filter("Rojo / Argon project", &["json"]);
            if let Some(dir) = std::path::Path::new(&self.file_sync.pick)
                .parent()
                .filter(|d| d.is_dir())
            {
                d = d.set_directory(dir);
            }
            self.dialogs.start(Purpose::FileSyncProject, d, Kind::PickFile);
        }
    }

    // ------------------------------------------------------------ Mapping tab

    fn file_sync_mapping_tab(&mut self, ui: &mut egui::Ui) {
        if self.file_sync.att.is_none() {
            if let Some(p) = &self.project {
                let root = p.root.clone();
                let mapped: Vec<String> = p
                    .mapped
                    .iter()
                    .map(|m| m.strip_prefix(&root).unwrap_or(m).display().to_string())
                    .collect();
                card(ui, |ui| {
                    section_title(ui, "list-tree", "Mapped Project Paths");
                    ui.add_space(6.0);
                    if mapped.is_empty() {
                        ui.label(
                            RichText::new("No mapped disk paths in this project.")
                                .size(12.0)
                                .color(theme::text_dim()),
                        );
                    } else {
                        for rel in &mapped {
                            ui.horizontal(|ui| {
                                let (ir, _) =
                                    ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                ti::paint(ui.painter(), ir, "folder", theme::select());
                                ui.label(
                                    RichText::new(rel)
                                        .monospace()
                                        .size(12.0)
                                        .color(theme::text()),
                                );
                            });
                        }
                    }
                });
                return;
            }

            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                    ti::paint(ui.painter(), ir, "list-tree", theme::text_dim());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("No project attached")
                            .size(13.0)
                            .strong()
                            .color(theme::text()),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Attach a project folder on the Sync tab to inspect how disk folders map to Roblox services.",
                            )
                            .size(11.5)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                    ui.add_space(8.0);
                    if secondary_btn(ui, "Go to Sync").clicked() {
                        self.file_sync.tab = Tab::Sync;
                    }
                    ui.add_space(4.0);
                });
            });
            return;
        }

        // Filter bar
        ui.horizontal(|ui| {
            let has_q = !self.file_sync.mapping_filter.is_empty();
            let clear_w = if has_q { 24.0 } else { 0.0 };
            let field_w = (ui.available_width() - clear_w - if has_q { 4.0 } else { 0.0 }).max(80.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.file_sync.mapping_filter)
                    .hint_text("Filter mapped paths or files…")
                    .desired_width(field_w),
            );
            if has_q && icon_btn(ui, "x", "Clear filter", None).clicked() {
                self.file_sync.mapping_filter.clear();
            }
        });

        let needle = self.file_sync.mapping_filter.trim().to_lowercase();
        let Some(a) = self.file_sync.att.as_ref() else { return };
        let total_paths = a.mappings.len();
        let in_place = a.mappings.iter().filter(|m| m.has).count();
        let missing = total_paths.saturating_sub(in_place);
        let total_files: usize = a.mappings.iter().map(|m| m.files).sum();

        // Summary stats row
        ui.horizontal_wrapped(|ui| {
            stat_pill(ui, &format!("{total_paths} paths"), theme::text_dim());
            stat_pill(ui, &format!("{in_place} in place"), GREEN);
            if missing > 0 {
                stat_pill(ui, &format!("{missing} missing"), theme::warn());
            }
            stat_pill(ui, &format!("{total_files} file{}", plural(total_files)), theme::accent());
        });

        // Group mappings by top-level service
        let mut groups: Vec<(String, Vec<MapRow>)> = Vec::new();
        for m in &a.mappings {
            if !needle.is_empty()
                && !m.place.to_lowercase().contains(&needle)
                && !m.disk.to_lowercase().contains(&needle)
            {
                continue;
            }
            let top = m.place.split('.').next().unwrap_or("").to_string();
            match groups.iter_mut().find(|(g, _)| *g == top) {
                Some((_, v)) => v.push(m.clone()),
                None => groups.push((top, vec![m.clone()])),
            }
        }

        if groups.is_empty() {
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("No mappings match your filter.")
                            .size(12.0)
                            .color(theme::text_dim()),
                    );
                    ui.add_space(6.0);
                });
            });
            return;
        }

        let mut select_path: Option<String> = None;
        let mut toggle_service: Option<String> = None;

        for (service, rows) in groups {
            let folded = self.file_sync.folded_services.contains(&service);
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                // Collapsible service header
                let (hr, hresp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 22.0), Sense::click());
                let hp = ui.painter_at(hr);
                if hresp.hovered() {
                    hp.rect_filled(hr, CornerRadius::same(4), theme::hover_bg());
                }
                ti::paint(
                    &hp,
                    Rect::from_center_size(Pos2::new(hr.min.x + 8.0, hr.center().y), Vec2::splat(13.0)),
                    if folded { "chevron-right" } else { "chevron-down" },
                    theme::text_dim(),
                );
                crate::icons::paint_class_icon(
                    &hp,
                    Rect::from_center_size(Pos2::new(hr.min.x + 25.0, hr.center().y), Vec2::splat(16.0)),
                    &service,
                );
                hp.text(
                    Pos2::new(hr.min.x + 38.0, hr.center().y),
                    egui::Align2::LEFT_CENTER,
                    &service,
                    FontId::proportional(12.5),
                    theme::text(),
                );
                hp.text(
                    Pos2::new(hr.max.x - 6.0, hr.center().y),
                    egui::Align2::RIGHT_CENTER,
                    format!("{}", rows.len()),
                    FontId::monospace(11.0),
                    theme::text_dim(),
                );
                if hresp.clicked() {
                    toggle_service = Some(service.clone());
                }

                if !folded {
                    ui.add_space(3.0);
                    for m in rows {
                        let rest = m
                            .place
                            .strip_prefix(&service)
                            .unwrap_or(&m.place)
                            .trim_start_matches('.');
                        let depth = rest.matches('.').count();
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), 25.0),
                            if m.has { Sense::click() } else { Sense::hover() },
                        );
                        let painter = ui.painter_at(rect);
                        if resp.hovered() {
                            painter.rect_filled(rect, CornerRadius::same(5), theme::hover_bg());
                        }
                        let x0 = rect.min.x + 12.0 + (depth.min(4) as f32) * 12.0;
                        crate::icons::paint_class_icon(
                            &painter,
                            Rect::from_center_size(
                                Pos2::new(x0 + 10.0, rect.center().y),
                                Vec2::splat(15.0),
                            ),
                            &m.class,
                        );
                        let name_end = painter
                            .text(
                                Pos2::new(x0 + 22.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                if rest.is_empty() { &service } else { leaf(rest) },
                                FontId::proportional(12.0),
                                if m.has { theme::text() } else { theme::text_dim() },
                            )
                            .max
                            .x;
                        let dot = Pos2::new(rect.max.x - 9.0, rect.center().y);
                        painter.circle_filled(dot, 3.2, if m.has { GREEN } else { theme::warn() });

                        let disk_g = painter.layout_no_wrap(
                            m.disk.clone(),
                            FontId::monospace(10.5),
                            theme::text_dim(),
                        );
                        let room = dot.x - 10.0 - (name_end + 10.0);
                        if room > 36.0 {
                            let clip = Rect::from_min_max(
                                Pos2::new(name_end + 10.0, rect.min.y),
                                Pos2::new(dot.x - 10.0, rect.max.y),
                            );
                            let x = (clip.max.x - disk_g.size().x).max(clip.min.x);
                            ui.painter_at(clip).galley(
                                Pos2::new(x, rect.center().y - disk_g.size().y * 0.5),
                                disk_g,
                                theme::text_dim(),
                            );
                        }
                        let resp = resp.on_hover_text(format!(
                            "{} ← {}\n{} file{}{}",
                            m.place,
                            m.disk,
                            m.files,
                            plural(m.files),
                            if m.has {
                                "\nClick to select in Explorer"
                            } else {
                                "\nNot in the place yet: a sync creates it"
                            }
                        ));
                        if m.has && resp.clicked() {
                            select_path = Some(m.place.clone());
                        }
                    }
                }
            });
        }

        if let Some(svc) = toggle_service {
            if !self.file_sync.folded_services.remove(&svc) {
                self.file_sync.folded_services.insert(svc);
            }
        }
        if let Some(p) = select_path {
            if let Ok(r) = crate::mcp::tree::resolve(&self.game.doc, &p) {
                self.select(vec![r]);
            }
        }
    }

    // ------------------------------------------------------------ Settings tab

    fn file_sync_settings_tab(&mut self, ui: &mut egui::Ui) {
        let has_project = self.project.is_some() || self.file_sync.att.is_some();
        if has_project {
            let mut sub = self.file_sync.settings_subtab;
            segmented_choice(
                ui,
                "fs_settings_subtab",
                &mut sub,
                &[
                    (SettingsSubtab::Sync, "Sync Settings"),
                    (SettingsSubtab::Project, "Project Config"),
                ],
            );
            self.file_sync.settings_subtab = sub;
            ui.add_space(4.0);
        } else {
            self.file_sync.settings_subtab = SettingsSubtab::Sync;
        }

        match self.file_sync.settings_subtab {
            SettingsSubtab::Project if has_project => {
                self.file_sync_project_config_inline_ui(ui);
            }
            _ => self.file_sync_global_settings_ui(ui),
        }
    }

    fn file_sync_global_settings_ui(&mut self, ui: &mut egui::Ui) {
        let mut s = self.file_sync.settings.clone();

        // Attachment & Automation card
        card(ui, |ui| {
            section_title(ui, "link", "Attachment & Automation");
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 10.0;

            combo_setting(
                ui,
                "fs_set_initial",
                "Initial Sync",
                s.initial.hint(),
                &mut s.initial,
                &Initial::ALL.map(|i| (i, i.label())),
            );
            toggle_setting(
                ui,
                "Live Hydrate",
                "Create instances for mapped files missing from the place on attach",
                &mut s.hydrate,
            );
            toggle_setting(
                ui,
                "Auto Attach",
                "Re-attach remembered projects automatically when a place opens",
                &mut s.auto_attach,
            );
            let mut keep = (s.keep_unknowns_live, s.keep_unknowns);
            combo_setting(
                ui,
                "fs_set_unknowns",
                "Keep Unknowns",
                "Keep instances inside mapped folders that have no matching file on disk",
                &mut keep,
                &[
                    ((true, false), "Live places"),
                    ((true, true), "Always"),
                    ((false, true), "Local places"),
                    ((false, false), "Never"),
                ],
            );
            (s.keep_unknowns_live, s.keep_unknowns) = keep;
        });

        ui.add_space(4.0);

        // Two-Way Sync card
        card(ui, |ui| {
            section_title(ui, "arrows-exchange", "Two-Way Sync");
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 10.0;

            toggle_setting(
                ui,
                "Two-Way Sync",
                "Write Studio edits back to their files on disk",
                &mut s.two_way,
            );

            let on = s.two_way;
            ui.add_enabled_ui(on, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin { left: 10, right: 0, top: 0, bottom: 0 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 8.0;
                        toggle_setting(
                            ui,
                            "Syncback Properties",
                            "Write all properties, not just script sources and names",
                            &mut s.syncback_props,
                        );
                        toggle_setting(
                            ui,
                            "Only Code",
                            "Restrict write-back to scripts and script containers",
                            &mut s.code_only,
                        );
                    });
            });

            toggle_setting(
                ui,
                "Open in External Editor",
                "Open synced scripts in your OS default editor instead of Rustudio",
                &mut s.open_in_editor,
            );
        });

        ui.add_space(4.0);

        // Safety & Batching card
        card(ui, |ui| {
            section_title(ui, "shield-check", "Safety & Batching");
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 10.0;

            combo_setting(
                ui,
                "fs_set_prompts",
                "Confirm Changes",
                "Wait for approval before applying file changes to the place",
                &mut s.prompts,
                &Prompts::ALL.map(|p| (p, p.label())),
            );
            ui.add_enabled_ui(s.prompts == Prompts::Threshold, |ui| {
                number_setting(
                    ui,
                    "Changes Threshold",
                    "Prompt when a batch exceeds this many changes",
                    &mut s.threshold,
                    0..=10_000,
                    "changes",
                );
            });
            combo_setting(
                ui,
                "fs_set_deletes",
                "Confirm Deletes",
                "Always wait for OK when a batch deletes instances",
                &mut s.ask_deletes,
                &AskDeletes::ALL.map(|a| (a, a.label())),
            );
            number_setting(
                ui,
                "Live Batch Size",
                "Instances sent per 250ms tick in Team Create (0 = all at once)",
                &mut s.live_batch,
                0..=10_000,
                "inst",
            );
            number_setting(
                ui,
                "Diff Lines Limit",
                "Maximum diff lines rendered in the pending change list",
                &mut s.diff_lines,
                10..=100_000,
                "lines",
            );
            ui.label(RichText::new("Log Verbosity").size(12.5).color(theme::text()));
            segmented_choice(
                ui,
                "fs_set_log_level",
                &mut s.log_level,
                &[
                    (LogLevel::Error, "Errors"),
                    (LogLevel::Warn, "Warn"),
                    (LogLevel::Info, "Info"),
                    (LogLevel::Verbose, "Verbose"),
                ],
            );
        });

        // Remembered Places card
        if !s.remembered.is_empty() {
            ui.add_space(4.0);
            let mut forget = None;
            let list = s.remembered.clone();
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    section_title(ui, "history", "Remembered Places");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        stat_pill(ui, &list.len().to_string(), theme::text_dim());
                    });
                });
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                for r in &list {
                    let place_name = if r.label.is_empty() {
                        r.place.clone()
                    } else {
                        r.label.clone()
                    };
                    let project_name = project_label(&r.project);
                    let is_cloud = r.place.starts_with("place:");
                    let tip = format!("{}\n→ {}", r.place, r.project.display());
                    egui::Frame::new()
                        .fill(theme::panel())
                        .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.65)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (ir, _) =
                                    ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                ti::paint(
                                    ui.painter(),
                                    ir,
                                    if is_cloud { "cloud" } else { "file" },
                                    theme::text_dim(),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if icon_btn(ui, "x", "Forget remembered binding", None)
                                        .clicked()
                                    {
                                        forget = Some(r.place.clone());
                                    }
                                    stat_pill(ui, &project_name, theme::accent());
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&place_name)
                                                    .size(12.0)
                                                    .color(theme::text()),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&tip);
                                    });
                                });
                            });
                        });
                }
            });
            if let Some(p) = forget {
                s.remember(&p, None);
            }
        }

        if s != self.file_sync.settings {
            self.file_sync.settings = s;
            self.file_sync.save_settings();
        }
    }

    // ------------------------------------------------------------ Log tab

    fn file_sync_log_tab(&mut self, ui: &mut egui::Ui) {
        #[derive(Clone, Copy, PartialEq)]
        enum Show {
            All,
            Changes,
            Warnings,
            Errors,
        }
        const SHOW: [(Show, &str); 4] = [
            (Show::All, "All"),
            (Show::Changes, "Changes"),
            (Show::Warnings, "Warn"),
            (Show::Errors, "Errors"),
        ];

        let fid = egui::Id::new("filesync_log_show");
        let tid = egui::Id::new("filesync_log_text");
        let mut show = SHOW[ui.ctx().data(|d| d.get_temp::<usize>(fid)).unwrap_or(0) % 4].0;
        let mut text: String = ui.ctx().data(|d| d.get_temp(tid)).unwrap_or_default();
        let mut clear = false;

        // Filter toolbar
        segmented_choice(ui, "fs_log_filter_seg", &mut show, &SHOW);
        ui.horizontal(|ui| {
            let field_w = (ui.available_width() - 30.0).max(80.0);
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text("Filter log messages…")
                    .desired_width(field_w),
            );
            if icon_btn(ui, "clear-all", "Clear log", None).clicked() {
                clear = true;
            }
        });

        let i = SHOW.iter().position(|(v, _)| *v == show).unwrap_or(0);
        ui.ctx().data_mut(|d| {
            d.insert_temp(fid, i);
            d.insert_temp(tid, text.clone());
        });
        if clear {
            self.file_sync.log.clear();
        }

        let level = self.file_sync.settings.log_level;
        let needle = text.to_lowercase();
        let entries: Vec<_> = self
            .file_sync
            .log
            .iter()
            .filter(|e| e.level <= level)
            .filter(|e| {
                let keep = match show {
                    Show::All => true,
                    Show::Changes => e.file.is_some() && e.level == LogLevel::Info,
                    Show::Warnings => e.level <= LogLevel::Warn,
                    Show::Errors => e.level == LogLevel::Error || e.ok == Some(false),
                };
                keep && (needle.is_empty()
                    || e.text.to_lowercase().contains(&needle)
                    || e.file
                        .as_ref()
                        .is_some_and(|f| f.to_lowercase().contains(&needle)))
            })
            .collect();

        if entries.is_empty() {
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    ti::paint(ui.painter(), ir, "terminal", theme::text_dim());
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(if self.file_sync.log.is_empty() {
                            "No sync activity logged yet."
                        } else {
                            "No log entries match the current filter."
                        })
                        .size(12.0)
                        .color(theme::text_dim()),
                    );
                    ui.add_space(8.0);
                });
            });
            return;
        }

        let font = FontId::monospace(11.5);
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            for e in entries {
                let col = match (e.level, e.ok) {
                    (LogLevel::Error, _) | (_, Some(false)) => crate::output_panel::ERROR,
                    (LogLevel::Warn, _) => crate::output_panel::WARN,
                    (LogLevel::Verbose, _) => theme::text_dim(),
                    _ if e.file.is_some() => crate::output_panel::PRINT,
                    _ => crate::output_panel::INFO,
                };
                let mut job = egui::text::LayoutJob::default();
                let fmt = |c: Color32| egui::TextFormat {
                    font_id: font.clone(),
                    color: c,
                    ..Default::default()
                };
                job.append(&format!("{}  ", e.at), 0.0, fmt(theme::text_dim()));
                job.append(&e.text, 0.0, fmt(col));
                if let Some(f) = &e.file {
                    job.append(&format!("  {f}"), 0.0, fmt(theme::text_dim()));
                }
                if let Some(s) = &e.status {
                    job.append(
                        &format!("  [{s}]"),
                        0.0,
                        fmt(if e.ok == Some(false) {
                            crate::output_panel::ERROR
                        } else if e.ok == Some(true) {
                            GREEN
                        } else {
                            theme::warn()
                        }),
                    );
                }
                ui.add(egui::Label::new(job).wrap());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Harness, RustudioApp, Tab as DockTab};

    fn render_panel(ctx: &egui::Context, ed: &mut Editor, width: f32) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 640.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ed.file_sync_panel_ui(ui);
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn unified_panel_renders_all_tabs_and_hotlinks_project_views() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = RustudioApp::new_in(&ctx, None, None, None, Harness::test_empty(), false);
        let ed = &mut app.ed;

        // Unattached: every tab renders cleanly across narrow and standard widths.
        for width in [260.0_f32, 360.0] {
            for tab in [Tab::Sync, Tab::Mapping, Tab::Settings, Tab::Log] {
                ed.file_sync.tab = tab;
                render_panel(&ctx, ed, width);
            }
        }

        // File > Save as Project Folder hotlinks straight into the File Sync panel.
        ed.ui.panel_requests.clear();
        ed.open_export_dialog();
        assert_eq!(ed.file_sync.tab, Tab::Sync);
        assert!(ed.project_export.is_some());
        assert_eq!(ed.ui.panel_requests.last(), Some(&(DockTab::FileSync, Some(true))));
        render_panel(&ctx, ed, 320.0);
        ed.project_export = None;

        // Attach a minimal temporary Rojo project and verify attached tabs + Project Config hotlink.
        let dir = std::env::temp_dir().join(format!("rustudio-fs-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("default.project.json"),
            r#"{"name":"TestProj","tree":{"$className":"DataModel","ServerScriptService":{"$className":"ServerScriptService","Main":{"$path":"src/Main.server.luau"}}}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("src/Main.server.luau"), "print('hello')\n").unwrap();

        ed.file_sync_attach(&dir.join("default.project.json"), Initial::Preview)
            .expect("attach temp project");
        assert!(ed.file_sync.is_attached());
        assert!(ed.file_sync.pending.is_some());

        // Render pending changes + diff, mapping, sync settings, project config, log.
        ed.file_sync.tab = Tab::Sync;
        render_panel(&ctx, ed, 360.0);
        ed.file_sync_answer(true);
        assert!(ed.file_sync.pending.is_none());
        render_panel(&ctx, ed, 360.0); // Synced overview

        ed.file_sync.tab = Tab::Mapping;
        render_panel(&ctx, ed, 360.0);

        ed.file_sync.tab = Tab::Settings;
        ed.file_sync.settings_subtab = SettingsSubtab::Sync;
        render_panel(&ctx, ed, 360.0);

        // File > Project Settings hotlinks straight into Settings -> Project Config.
        ed.ui.panel_requests.clear();
        ed.open_settings_dialog();
        assert_eq!(ed.file_sync.tab, Tab::Settings);
        assert_eq!(ed.file_sync.settings_subtab, SettingsSubtab::Project);
        assert!(ed.project_settings.is_some());
        assert_eq!(ed.ui.panel_requests.last(), Some(&(DockTab::FileSync, Some(true))));
        render_panel(&ctx, ed, 360.0);

        ed.file_sync.tab = Tab::Log;
        render_panel(&ctx, ed, 360.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setting_split_row_never_overlaps_text_and_control() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        for width in [320.0_f32, 420.0, 560.0] {
            let mut text_max_x = 0.0_f32;
            let mut ctrl_min_x = f32::INFINITY;
            let mut val = Initial::Files;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, 200.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let subtitle = "Apply the files to the place at once (still asks over the changes threshold, and always in live places)";
                    let ctrl_w = 140.0;
                    let gap = 12.0;
                    let text_w = (ui.available_width() - ctrl_w - gap).max(60.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        let r_text = ui
                            .allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_min_width(text_w);
                                    ui.set_max_width(text_w);
                                    ui.add(egui::Label::new(RichText::new("Initial Sync").size(12.5)).wrap());
                                    ui.add(egui::Label::new(RichText::new(subtitle).size(11.0)).wrap());
                                },
                            )
                            .response
                            .rect;
                        text_max_x = r_text.max.x;
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let r_ctrl = egui::ComboBox::from_id_salt("test_combo_overlap")
                                .width(126.0)
                                .selected_text(val.label())
                                .show_ui(ui, |ui| {
                                    for i in Initial::ALL {
                                        ui.selectable_value(&mut val, i, i.label());
                                    }
                                })
                                .response
                                .rect;
                            ctrl_min_x = r_ctrl.min.x;
                        });
                    });
                });
            });
            out.textures_delta.clear();
            assert!(
                text_max_x + 4.0 <= ctrl_min_x,
                "width={width}: text_max_x ({text_max_x}) overlapped ctrl_min_x ({ctrl_min_x})"
            );
        }
    }
}
