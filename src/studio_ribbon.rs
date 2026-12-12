//! Studio's top row (run type, Play / Pause / Stop, the ribbon tabs, the
//! account) and the ribbon tabs' buttons, as in an offline Studio
//! (checks/ui/studio/ribbon-*.png).

use egui::{Color32, Rect, Sense, Vec2};

use crate::app::{Editor, Tool};
use crate::studio_ui::{run_type_key, tab_rect_key, RibbonTab, RunType};
use rustudio_engine::theme;

/// The dragger settings drop-down's popup id (the `dragger_menu` action opens it).
pub(crate) const DRAGGER_MENU_ID: &str = "dragger_menu";
/// Model > Constraint drop-down's popup id (the `constraint_menu` action opens it).
pub(crate) const CONSTRAINT_MENU_ID: &str = "constraint_menu";

/// Model > Constraint's native menu, in Studio's order: two 10-row columns,
/// `(class, label)`. Weld is its own ribbon button; `rustudio_core::constraint`
/// handles 1-attachment, 2-part (`NoCollisionConstraint`), and 2-attachment
/// insertion from the current selection.
const CONSTRAINT_MENU_LEFT: &[(&str, &str)] = &[
    ("AlignPosition", "Align Position"),
    ("AlignOrientation", "Align Orientation"),
    ("AngularVelocity", "Angular Velocity"),
    ("AnimationConstraint", "Animation Constraint"),
    ("BallSocketConstraint", "Ball in Socket"),
    ("CylindricalConstraint", "Cylindrical"),
    ("HingeConstraint", "Hinge"),
    ("LinearVelocity", "Linear Velocity"),
    ("LineForce", "Line Force"),
    ("VectorForce", "Vector Force"),
];
const CONSTRAINT_MENU_RIGHT: &[(&str, &str)] = &[
    ("NoCollisionConstraint", "No Collision"),
    ("PlaneConstraint", "Plane"),
    ("PrismaticConstraint", "Prismatic"),
    ("RigidConstraint", "Rigid Constraint"),
    ("RodConstraint", "Rod"),
    ("RopeConstraint", "Rope"),
    ("SpringConstraint", "Spring"),
    ("Torque", "Torque"),
    ("TorsionSpringConstraint", "Torsion Spring"),
    ("UniversalConstraint", "Universal"),
];

// The ribbon creates a bounded child UI for all built-in and addon cells.
const ICON_STRIP: f32 = 32.0;
fn icons_only(ui: &egui::Ui) -> bool {
    ui.max_rect().height() <= ICON_STRIP + 0.1
}

fn divider(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(1.0, if icons_only(ui) { 24.0 } else { 46.0 }), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::divider());
    ui.add_space(4.0);
}

/// Horizontal offset applied to a ribbon button's icon when a dropdown arrow
/// sits beside it (matching Roblox Studio's split/dropdown ribbon cells).
const RIBBON_DROPDOWN_ICON_SHIFT_X: f32 = 8.0;

/// Dropdown chevron rect positioned beside the left-shifted 24px ribbon icon.
fn ribbon_dropdown_arrow_rect(button_rect: Rect) -> Rect {
    let icon_center_x = button_rect.center().x - RIBBON_DROPDOWN_ICON_SHIFT_X;
    let icon_center_y = button_rect.center().y - if button_rect.height() <= ICON_STRIP { 0.0 } else { 8.0 };
    Rect::from_center_size(egui::pos2(icon_center_x + 21.5, icon_center_y), Vec2::splat(11.0))
}

/// Studio's ribbon button: a 24-px icon over an 11-px label.
pub fn ribbon_button(ui: &mut egui::Ui, icon: &str, label: &str, active: bool, enabled: bool) -> egui::Response {
    ribbon_button_for(ui, icon, None, label, active, enabled)
}

/// Studio's ribbon button with an optional action key so Modern Studio Icons
/// can paint the matching Studio Ribbon PNG.
pub fn ribbon_button_for(
    ui: &mut egui::Ui,
    icon: &str,
    studio_action: Option<&str>,
    label: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    ribbon_button_impl(ui, icon, studio_action, None, label, active, enabled, false)
}

/// Studio's ribbon button with its icon shifted slightly left to make room for
/// a dropdown chevron on the right.
fn ribbon_button_dropdown_for(
    ui: &mut egui::Ui,
    icon: &str,
    studio_action: Option<&str>,
    label: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    ribbon_button_impl(ui, icon, studio_action, None, label, active, enabled, true)
}

/// Studio's ribbon button with an optional custom icon tint (used by programmable addon ribbon icons).
pub fn ribbon_button_tinted(
    ui: &mut egui::Ui,
    icon: &str,
    icon_tint: Option<Color32>,
    label: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    ribbon_button_impl(ui, icon, None, icon_tint, label, active, enabled, false)
}

fn ribbon_button_impl(
    ui: &mut egui::Ui,
    icon: &str,
    studio_action: Option<&str>,
    icon_tint: Option<Color32>,
    label: &str,
    active: bool,
    enabled: bool,
    has_dropdown: bool,
) -> egui::Response {
    let font = egui::FontId::proportional(11.5);
    let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), theme::text()).size().x);
    let min_w = if has_dropdown { 54.0 } else { 48.0 };
    let compact = icons_only(ui);
    let w = if compact { if has_dropdown { 44.0 } else { 36.0 } } else { (tw + 10.0).max(min_w) };
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, if compact { ICON_STRIP } else { 50.0 }), sense);
    let p = ui.painter();
    let shift_x = if has_dropdown { RIBBON_DROPDOWN_ICON_SHIFT_X } else { 0.0 };
    let icon_r = Rect::from_center_size(r.center() - Vec2::new(shift_x, if compact { 0.0 } else { 8.0 }), Vec2::splat(if compact { 21.0 } else { 24.0 }));
    if active {
        let active_bg = if theme::is_dark() {
            theme::active_tab().gamma_multiply(1.5)
        } else {
            theme::select_bg()
        };
        let expand = if has_dropdown { 4.5 } else { 5.0 };
        p.rect_filled(icon_r.expand(expand), 4.0, active_bg);
    } else if enabled && resp.hovered() {
        p.rect_filled(r, 4.0, theme::hover_bg());
    }
    let col = if !enabled {
        theme::text_dim().gamma_multiply(0.8)
    } else if active {
        if theme::appearance() == theme::Appearance::Dark {
            theme::selection_text()
        } else {
            theme::text()
        }
    } else {
        theme::text()
    };
    let tint = if enabled { Color32::WHITE } else { Color32::WHITE.gamma_multiply(0.45) };
    let painted = studio_action.is_some_and(|act| crate::addons::paint_studio_ribbon_icon(p, icon_r, act, tint));
    if !painted {
        let icon_color = icon_tint.unwrap_or_else(|| ribbon_icon_color(icon));
        let icon_color = if enabled { icon_color } else { icon_color.gamma_multiply(0.55) };
        rustudio_engine::ti::paint(p, icon_r, icon, icon_color);
    }
    if compact {
        if resp.long_touched() { egui::Tooltip::for_widget(&resp).show(|ui| { ui.label(label); }); }
        return resp.on_hover_text(label);
    }
    p.text(egui::pos2(r.center().x, r.max.y - 7.0), egui::Align2::CENTER_CENTER, label, font, col);
    resp
}

/// Palette audited against ../checks/ui/studio/ribbon-{Home,Model,Avatar,UI,Script,Plugins}.png.
/// Neutral tools follow the active theme's text contrast; light themes deepen accent hues for legibility.
fn ribbon_icon_color(icon: &str) -> Color32 {
    let dark = theme::appearance() == theme::Appearance::Dark;
    let rgb = match icon {
        "rs-bee-animate" => {
            if dark { [247, 247, 255] } else { [32, 38, 48] }
        }
        "cube" | "circle-dot" | "link" | "link-plus" | "sparkles" | "squares-diagonal" | "squares-selected" | "squares" => {
            if dark { [183, 135, 242] } else { [118, 68, 196] }
        }
        "square-minus" => {
            if dark { [240, 120, 120] } else { [196, 52, 52] }
        }
        "mountain" => {
            if dark { [89, 210, 190] } else { [18, 136, 118] }
        }
        "user-plus" | "user-cog" | "accessible" | "hanger" | "shirt" | "checklist" |
        "movie" | "chart-line" => {
            if dark { [255, 160, 35] } else { [186, 102, 0] }
        }
        "app-window" | "square" | "typography" | "forms" | "border-corner-rounded" |
        "layout-list" | "aspect-ratio" => {
            if dark { [229, 126, 174] } else { [176, 56, 118] }
        }
        "file-code" | "indent-increase" | "search" | "list-numbers" | "terminal-2" |
        "terminal" | "point" | "stack-2" | "chart-bar" | "activity" | "binary" => {
            if dark { [190, 218, 86] } else { [92, 134, 18] }
        }
        _ => {
            if dark {
                return Color32::from_rgb(225, 229, 241);
            } else {
                return theme::text();
            }
        }
    };
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

/// One row of Model > Constraint's native menu: the class's glyph and its
/// Studio label.
fn constraint_menu_entry(ui: &mut egui::Ui, entry: Option<(&str, &str)>, act: &mut Option<String>) {
    let Some((class, label)) = entry else {
        ui.label("");
        return;
    };
    ui.horizontal(|ui| {
        crate::icons::class_icon(ui, class, 16.0);
        if ui.add(egui::Button::selectable(false, label)).clicked() {
            *act = Some(format!("constraint:{class}"));
            ui.close();
        }
    });
}

/// A top-row icon button (Play, Pause, Stop, Notifications…).
fn top_icon(ui: &mut egui::Ui, icon: &str, color: Color32, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), sense);
    if enabled && resp.hovered() {
        ui.painter().rect_filled(r, 3.0, theme::hover_bg());
    }
    let col = if enabled { color } else { color.gamma_multiply(0.35) };
    rustudio_engine::ti::paint(ui.painter(), r.shrink2(Vec2::new(4.0, 4.0)), icon, col);
    resp
}

fn tool_key(t: Tool) -> &'static str {
    match t {
        Tool::None => "tool.none",
        Tool::Transform => "tool.transform",
        Tool::Select => "tool.select",
        Tool::Move => "tool.move",
        Tool::Scale => "tool.scale",
        Tool::Rotate => "tool.rotate",
        Tool::Lock => "tool.lock",
    }
}

/// Computes `(tab, width)` for each ribbon tab, total width of tabs only, and total width including `+`.
fn measure_ribbon_tabs(ui: &egui::Ui) -> (Vec<(RibbonTab, f32)>, f32, f32) {
    let font = egui::FontId::proportional(13.0);
    let gap = 4.0;
    let mut widths = Vec::with_capacity(RibbonTab::ALL.len());
    let mut tabs_only = 0.0_f32;
    for (i, t) in RibbonTab::ALL.into_iter().enumerate() {
        let tw = ui
            .painter()
            .layout_no_wrap(t.label().into(), font.clone(), theme::text())
            .size()
            .x;
        let w = (tw + 30.0).max(60.0);
        if i > 0 {
            tabs_only += gap;
        }
        tabs_only += w;
        widths.push((t, w));
    }
    // Gap + "+" button.
    let total_with_plus = tabs_only + 8.0 + 24.0;
    (widths, tabs_only, total_with_plus)
}

/// Paints a smooth horizontal alpha fade-out from transparent on the left to
/// solid `bg` on the right (matching Studio's ribbon tab overflow fade before `⋮`).
fn paint_right_fade(painter: &egui::Painter, rect: Rect, bg: Color32) {
    if rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_top(), uv, color: Color32::TRANSPARENT });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_top(), uv, color: bg });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_bottom(), uv, color: bg });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_bottom(), uv, color: Color32::TRANSPARENT });
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// Paints a smooth horizontal alpha fade-out from solid `bg` on the left to
/// transparent on the right (used on the left overflow edge of a scrolled ribbon).
fn paint_left_fade(painter: &egui::Painter, rect: Rect, bg: Color32) {
    if rect.width() <= 0.5 || rect.height() <= 0.5 {
        return;
    }
    let mut mesh = egui::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_top(), uv, color: bg });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_top(), uv, color: Color32::TRANSPARENT });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.right_bottom(), uv, color: Color32::TRANSPARENT });
    mesh.vertices.push(egui::epaint::Vertex { pos: rect.left_bottom(), uv, color: bg });
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

#[derive(Clone, Default)]
struct RibbonScrollState {
    last_tab: Option<RibbonTab>,
    scroll_x: f32,
    target_x: Option<f32>,
    vel_x: f32,
    content_w: f32,
    dragging: bool,
    drag_accum: Vec2,
}

impl Editor {
    fn right_controls_width(&self, ui: &egui::Ui, compact_extras: bool, compact_collab: bool) -> f32 {
        let spacing = if compact_collab {
            2.0
        } else if compact_extras {
            4.0
        } else {
            6.0
        };
        let collab_w = if compact_collab {
            24.0
        } else {
            let tw = ui
                .painter()
                .layout_no_wrap(
                    "Collaborate".into(),
                    egui::FontId::proportional(13.0),
                    theme::text(),
                )
                .size()
                .x;
            tw + ui.spacing().button_padding.x * 2.0 + 4.0
        };
        let mut items = vec![
            24.0, // account
            24.0, // bell
            24.0, // users-group
            24.0, // share
            collab_w,
            self.mcp_top_button_width(ui, compact_extras),
            self.assistant_top_button_width(ui, compact_extras),
        ];
        let fs_w = self.file_sync_top_button_width(ui, compact_extras);
        if fs_w > 0.0 {
            items.push(fs_w);
        }
        items.iter().sum::<f32>() + spacing * (items.len().saturating_sub(1) as f32)
    }

    fn paint_ribbon_tabs_studio(
        &mut self,
        ui: &mut egui::Ui,
        row_rect: Rect,
        slot_left: f32,
        slot_right: f32,
    ) {
        let slot_w = (slot_right - slot_left).max(0.0);
        if slot_w <= 0.5 {
            for t in RibbonTab::ALL {
                self.ui_rects.insert(tab_rect_key(t), Rect::NOTHING);
            }
            return;
        }
        let (widths, tabs_only_w, total_with_plus) = measure_ribbon_tabs(ui);
        let gap = 4.0;
        let y = row_rect.min.y;
        let h = row_rect.height().min(24.0);

        if total_with_plus <= slot_w + 0.5 {
            // Wide / normal: centered until hitting the left limit (`slot_left`), then stays pinned there.
            let mut x = (row_rect.center().x - total_with_plus / 2.0)
                .clamp(slot_left, (slot_right - total_with_plus).max(slot_left));
            for (i, (t, w)) in widths.into_iter().enumerate() {
                let r = Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
                let resp = ui.interact(r, egui::Id::new(("ribbon_tab", i)), Sense::click());
                let active = self.ui.tab == t;
                let bg = if active {
                    theme::active_tab()
                } else if resp.hovered() {
                    theme::hover_bg()
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter().rect_filled(r, 4.0, bg);
                let col = if active { theme::text() } else { theme::text().gamma_multiply(0.75) };
                let font = egui::FontId::proportional(13.0);
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, t.label(), font, col);
                self.ui_rects.insert(tab_rect_key(t), r);
                if resp.clicked() {
                    self.ui.space.pick_tab(self.ui.tab, t);
                    self.ui.tab = t;
                }
                x += w + gap;
            }
            let plus = Rect::from_min_size(egui::pos2(x + 4.0, y), egui::vec2(24.0, h));
            let font = egui::FontId::proportional(15.0);
            ui.painter().text(plus.center(), egui::Align2::CENTER_CENTER, "+", font, theme::text_dim());
            ui.interact(plus, egui::Id::new("ribbon_tab_add"), Sense::hover())
                .on_hover_text("Custom tabs: not in rustudio yet");
            return;
        }

        // Narrow (Studio overflow): tabs stay anchored at `slot_left`, `+` turns into `⋮`
        // pinned to the right edge of the tab slot, and overflowing tabs fade smoothly behind `⋮`.
        let dots_w = 26.0_f32.min(slot_w);
        let dots_rect = Rect::from_min_size(
            egui::pos2((slot_right - dots_w).max(slot_left), y),
            Vec2::new(dots_w, h),
        );
        let tabs_right = (dots_rect.min.x - 2.0).max(slot_left);
        let tabs_clip = Rect::from_min_max(egui::pos2(slot_left, y), egui::pos2(tabs_right, y + h));

        if tabs_clip.width() > 1.0 {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tabs_clip));
            child.set_clip_rect(tabs_clip);
            let mut x = slot_left;
            for (i, (t, w)) in widths.into_iter().enumerate() {
                let r = Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
                let vis = r.intersect(tabs_clip);
                let resp = if vis.width() > 2.0 {
                    child.interact(vis, egui::Id::new(("ribbon_tab", i)), Sense::click())
                } else {
                    child.interact(Rect::NOTHING, egui::Id::new(("ribbon_tab", i)), Sense::hover())
                };
                let active = self.ui.tab == t;
                let bg = if active {
                    theme::active_tab()
                } else if resp.hovered() {
                    theme::hover_bg()
                } else {
                    Color32::TRANSPARENT
                };
                child.painter().rect_filled(r, 4.0, bg);
                let col = if active { theme::text() } else { theme::text().gamma_multiply(0.75) };
                let font = egui::FontId::proportional(13.0);
                child.painter().text(r.center(), egui::Align2::CENTER_CENTER, t.label(), font, col);
                self.ui_rects.insert(tab_rect_key(t), vis);
                if resp.clicked() {
                    self.ui.space.pick_tab(self.ui.tab, t);
                    self.ui.tab = t;
                }
                x += w + gap;
            }
            if tabs_only_w > tabs_clip.width() + 0.5 {
                let fade_w = 28.0_f32.min(tabs_clip.width());
                let fade_rect = Rect::from_min_max(
                    egui::pos2(tabs_clip.max.x - fade_w, tabs_clip.min.y),
                    tabs_clip.max,
                );
                paint_right_fade(child.painter(), fade_rect, theme::panel());
            }
        } else {
            for t in RibbonTab::ALL {
                self.ui_rects.insert(tab_rect_key(t), Rect::NOTHING);
            }
        }

        // Studio's vertical three-dots overflow menu (`⋮`), pinned right beside the right controls.
        let popup_id = egui::Id::new("ribbon_tabs_overflow_popup");
        let is_open = egui::Popup::is_id_open(ui.ctx(), popup_id);
        let dots_resp = ui
            .interact(dots_rect, egui::Id::new("ribbon_tabs_overflow_btn"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let dots_bg = if is_open {
            theme::active_tab()
        } else if dots_resp.hovered() {
            theme::hover_bg()
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(dots_rect, 4.0, dots_bg);
        let dots_col = if is_open || dots_resp.hovered() {
            theme::text()
        } else {
            theme::text().gamma_multiply(0.85)
        };
        rustudio_engine::ti::paint(
            ui.painter(),
            Rect::from_center_size(dots_rect.center(), Vec2::splat(15.0)),
            "dots-vertical",
            dots_col,
        );
        self.ui_rects.insert("ribbon.overflow", dots_rect);

        egui::Popup::from_toggle_button_response(&dots_resp)
            .id(popup_id)
            .align(egui::RectAlign::BOTTOM_END)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .frame(
                egui::Frame::popup(ui.style())
                    .fill(theme::panel_dark())
                    .stroke(egui::Stroke::new(1.0, theme::divider()))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::same(4)),
            )
            .show(|ui| {
                ui.set_min_width(116.0);
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
                let font = egui::FontId::proportional(13.0);
                for (i, t) in RibbonTab::ALL.into_iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(116.0, 26.0), Sense::click());
                    let active = self.ui.tab == t;
                    let bg = if active {
                        theme::active_tab()
                    } else if resp.hovered() {
                        theme::hover_bg()
                    } else {
                        Color32::TRANSPARENT
                    };
                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(r, 4.0, bg);
                    }
                    ui.painter().text(
                        egui::pos2(r.min.x + 10.0, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        t.label(),
                        font.clone(),
                        theme::text(),
                    );
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.ui.space.pick_tab(self.ui.tab, t);
                        self.ui.tab = t;
                        ui.close();
                    }
                    let _ = i;
                }
                ui.add_space(2.0);
                let (sep_r, _) = ui.allocate_exact_size(Vec2::new(116.0, 1.0), Sense::hover());
                ui.painter().rect_filled(sep_r.shrink2(Vec2::new(4.0, 0.0)), 0.0, theme::divider());
                ui.add_space(2.0);
                let (add_r, add_resp) = ui.allocate_exact_size(Vec2::new(116.0, 26.0), Sense::hover());
                ui.painter().text(
                    egui::pos2(add_r.min.x + 10.0, add_r.center().y),
                    egui::Align2::LEFT_CENTER,
                    "Add",
                    font,
                    theme::text_dim(),
                );
                add_resp.on_hover_text("Custom tabs: not in rustudio yet");
            });
    }

    /// Under the menus: run type, Play / Pause / Stop, the ribbon tabs in
    /// the middle, the account at the right (Studio's layout). Stays single-row:
    /// tabs stop at the left limit, `+` turns into `⋮` with the tab dropdown
    /// pinned on the right, and overflowing tabs fade smoothly behind `⋮`.
    pub fn studio_top_row(&mut self, ui: &mut egui::Ui) {
        let mode = self.game.play.as_ref().map(|p| p.mode);

        let mut left_end = ui.cursor().min.x;
        let mut right_start = ui.max_rect().max.x;
        let row1_resp = ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
            let mut picked = None;
            let resp = egui::ComboBox::from_id_salt("run_type")
                .width(80.0)
                .selected_text(self.ui.run_type.label())
                .show_ui(ui, |ui| {
                    for t in RunType::ALL {
                        let b = egui::Button::selectable(self.ui.run_type == t, t.label());
                        let r = ui.add_enabled(t.available(), b);
                        self.ui_rects.insert(run_type_key(t), r.rect);
                        if r.clicked() {
                            picked = Some(t);
                        }
                    }
                })
                .response;
            self.ui_rects.insert("test.type", resp.rect);
            if let Some(t) = picked {
                self.ui.run_type = t;
            }
            if mode.is_none() && self.ui.run_type == RunType::ServerClients {
                let mut count = self.ui.server_client_count.min(8);
                let label = if count == 1 {
                    "1 Player".to_string()
                } else {
                    format!("{count} Players")
                };
                let resp = egui::ComboBox::from_id_salt("server_client_count")
                    .width(74.0)
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for n in 0..=8u8 {
                            let text = if n == 1 {
                                "1 Player".to_string()
                            } else {
                                format!("{n} Players")
                            };
                            if ui.selectable_value(&mut count, n, text).clicked() {
                                self.ui.server_client_count = n;
                                self.ui.layout_dirty = true;
                            }
                        }
                    })
                    .response;
                self.ui_rects.insert("test.client_count", resp.rect);

                let embedded = self.ui.popped_class == Some(egui::ViewportClass::EmbeddedWindow);
                let os_ok = crate::studio_ui::PlayClientOpenMode::os_window_supported() && !embedded;
                let mut open_mode = self.ui.play_client_open_mode.effective(embedded);
                let mode_resp = egui::ComboBox::from_id_salt("server_client_open_mode")
                    .width(92.0)
                    .selected_text(open_mode.label())
                    .show_ui(ui, |ui| {
                        ui.set_min_width(126.0);
                        for m in crate::studio_ui::PlayClientOpenMode::ALL {
                            let enabled = os_ok || m != crate::studio_ui::PlayClientOpenMode::OsWindow;
                            let r = ui.add_enabled(
                                enabled,
                                egui::Button::selectable(open_mode == m, m.label()),
                            );
                            if r.clicked() {
                                open_mode = m;
                                self.ui.play_client_open_mode = m;
                                self.ui.layout_dirty = true;
                            }
                        }
                    })
                    .response
                    .on_hover_text("Where new Client views open by default");
                self.ui_rects.insert("test.client_open_mode", mode_resp.rect);

                let default_hq = self.ui.play_clients_default_hq;
                let hq_btn = egui::Button::new(
                    egui::RichText::new("HQ").size(10.5).color(if default_hq {
                        Color32::WHITE
                    } else {
                        theme::text_dim()
                    }),
                )
                .fill(if default_hq { theme::accent() } else { theme::panel_alt() })
                .corner_radius(3.0);
                let hq_resp = ui
                    .add_sized([28.0, 20.0], hq_btn)
                    .on_hover_text(if default_hq {
                        "Default to HQ ON — Server and all Clients start in Full Quality"
                    } else {
                        "Default to HQ — start Server and all Clients in Full Quality (disable background throttling)"
                    });
                self.ui_rects.insert("test.client_default_hq", hq_resp.rect);
                if hq_resp.clicked() {
                    self.ui.play_clients_default_hq = !self.ui.play_clients_default_hq;
                    self.ui.layout_dirty = true;
                }
            }
            let key = match self.ui.run_type {
                RunType::Test => " (F5)",
                RunType::Run => " (F8)",
                RunType::ServerClients => " (F7)",
                _ => "",
            };
            let tip = match self.ui.run_type {
                RunType::ServerClients => format!(
                    "Server & Clients ({} {}){key}",
                    self.ui.server_client_count,
                    if self.ui.server_client_count == 1 { "Player" } else { "Players" }
                ),
                _ => format!("{}{key}", self.ui.run_type.label()),
            };
            let resp = top_icon(ui, "player-play-filled", theme::accent(), mode.is_none()).on_hover_text(tip);
            self.ui_rects.insert("test.play", resp.rect);
            if mode.is_none() && resp.clicked() {
                self.start_run(self.ui.run_type);
            }
            let resp = top_icon(ui, "player-pause-filled", theme::text(), false).on_hover_text("Pause: not in rustudio yet");
            self.ui_rects.insert("test.pause", resp.rect);
            let stop_tip = if self.game.is_multi_window() {
                "Stop Server & close all Client windows (Shift+F5)"
            } else {
                "Stop (Shift+F5)"
            };
            let resp = top_icon(ui, "player-stop-filled", Color32::from_rgb(200, 60, 60), mode.is_some())
                .on_hover_text(stop_tip);
            self.ui_rects.insert("test.stop", resp.rect);
            if mode.is_some() && resp.clicked() {
                self.stop_play();
            }
            if let Some((showing, client_count, viewed_client, multi_client, multi_window, focused_client, client_names, client_open, client_hq, server_hq)) = self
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
                        p.focused_client,
                        p.client_names.clone(),
                        p.client_windows.iter().map(|w| w.open).collect::<Vec<_>>(),
                        p.client_windows.iter().map(|w| w.full_quality).collect::<Vec<_>>(),
                        p.server_full_quality,
                    )
                })
            {
                use rustudio_engine::runtime::Side;
                if multi_window || multi_client || client_count > 1 {
                    let active_label = if multi_window {
                        match focused_client {
                            Some(idx) => client_names
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| format!("Player{}", idx + 1)),
                            None => format!("Server ({client_count})"),
                        }
                    } else if showing == Side::Server {
                        format!("Server ({client_count})")
                    } else {
                        client_names
                            .get(viewed_client)
                            .cloned()
                            .unwrap_or_else(|| format!("Player{}", viewed_client + 1))
                    };
                    let mut focus_server = false;
                    let mut focus_client: Option<usize> = None;
                    let mut disconnect_client: Option<usize> = None;
                    let mut toggle_server_hq = false;
                    let mut toggle_client_hq: Option<usize> = None;
                    let mut toggle_default_hq: Option<bool> = None;
                    let mut set_open_mode: Option<crate::studio_ui::PlayClientOpenMode> = None;
                    let mut add_client = false;
                    let embedded = self.ui.popped_class == Some(egui::ViewportClass::EmbeddedWindow);
                    let os_ok = crate::studio_ui::PlayClientOpenMode::os_window_supported() && !embedded;
                    let cur_open_mode = self.ui.play_client_open_mode.effective(embedded);
                    let cur_default_hq = self.ui.play_clients_default_hq;
                    let combo_resp = egui::ComboBox::from_id_salt("play_client_picker")
                        .width(106.0)
                        .selected_text(active_label)
                        .show_ui(ui, |ui| {
                            ui.set_min_width(188.0);
                            let srv_active = if multi_window {
                                focused_client.is_none()
                            } else {
                                showing == Side::Server
                            };
                            ui.horizontal(|ui| {
                                if ui
                                    .selectable_label(
                                        srv_active,
                                        egui::RichText::new("Server").color(if srv_active {
                                            Color32::from_rgb(80, 210, 125)
                                        } else {
                                            theme::text()
                                        }),
                                    )
                                    .on_hover_text("Focus Server view & inspect Server DataModel")
                                    .clicked()
                                {
                                    focus_server = true;
                                }
                                if multi_window {
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        let hq_btn = egui::Button::new(
                                            egui::RichText::new("HQ").size(10.0).color(if server_hq {
                                                Color32::WHITE
                                            } else {
                                                theme::text_dim()
                                            }),
                                        )
                                        .fill(if server_hq { theme::accent() } else { theme::panel_alt() })
                                        .corner_radius(3.0);
                                        if ui
                                            .add(hq_btn)
                                            .on_hover_text(if server_hq {
                                                "Full Quality ON — Server stays at full quality & frame rate even when unfocused"
                                            } else {
                                                "Pin Server to Full Quality (disable background throttling)"
                                            })
                                            .clicked()
                                        {
                                            toggle_server_hq = true;
                                        }
                                    });
                                }
                            });
                            if client_count > 0 {
                                ui.separator();
                            }
                            for idx in 0..client_count {
                                let label = client_names
                                    .get(idx)
                                    .cloned()
                                    .unwrap_or_else(|| format!("Player{}", idx + 1));
                                let is_open = !multi_window || client_open.get(idx).copied().unwrap_or(false);
                                let is_hq = client_hq.get(idx).copied().unwrap_or(false);
                                let is_active = if multi_window {
                                    focused_client == Some(idx)
                                } else {
                                    showing == Side::Client && viewed_client == idx
                                };
                                let text = if is_open {
                                    label.clone()
                                } else {
                                    format!("{label} (hidden)")
                                };
                                ui.horizontal(|ui| {
                                    if ui
                                        .selectable_label(is_active, text)
                                        .on_hover_text(if multi_window {
                                            if is_open {
                                                format!("Focus {label}'s window/tab")
                                            } else {
                                                format!("Show & focus {label}'s window")
                                            }
                                        } else {
                                            format!("View & control {label}")
                                        })
                                        .clicked()
                                    {
                                        focus_client = Some(idx);
                                    }
                                    if multi_client || multi_window {
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if multi_client
                                                && ui
                                                    .small_button(egui::RichText::new("×").color(Color32::from_rgb(220, 95, 95)))
                                                    .on_hover_text(format!("Disconnect {label} (Exit Client)"))
                                                    .clicked()
                                            {
                                                disconnect_client = Some(idx);
                                            }
                                            if multi_window {
                                                let hq_btn = egui::Button::new(
                                                    egui::RichText::new("HQ").size(10.0).color(if is_hq {
                                                        Color32::WHITE
                                                    } else {
                                                        theme::text_dim()
                                                    }),
                                                )
                                                .fill(if is_hq { theme::accent() } else { theme::panel_alt() })
                                                .corner_radius(3.0);
                                                if ui
                                                    .add(hq_btn)
                                                    .on_hover_text(if is_hq {
                                                        format!("Full Quality ON — {label} stays at full quality & frame rate even when unfocused")
                                                    } else {
                                                        format!("Pin {label} to Full Quality (disable background throttling)")
                                                    })
                                                    .clicked()
                                                {
                                                    toggle_client_hq = Some(idx);
                                                }
                                            }
                                        });
                                    }
                                });
                            }
                            if multi_client {
                                ui.separator();
                                let can_add = client_count < 8;
                                let add_btn = ui.add_enabled(
                                    can_add,
                                    egui::Button::new("+ Add Client").frame(false),
                                );
                                if add_btn
                                    .on_hover_text(if can_add {
                                        "Join an additional live Player into this Server"
                                    } else {
                                        "Maximum 8 concurrent clients reached"
                                    })
                                    .clicked()
                                {
                                    add_client = true;
                                }
                            }
                            if multi_window {
                                ui.separator();
                                let mut hq_def = cur_default_hq;
                                if ui
                                    .checkbox(&mut hq_def, "Default to HQ")
                                    .on_hover_text("Start new sessions and newly added Clients in Full Quality")
                                    .changed()
                                {
                                    toggle_default_hq = Some(hq_def);
                                }
                                ui.menu_button(
                                    format!("Open as: {}", cur_open_mode.label()),
                                    |ui| {
                                        for m in crate::studio_ui::PlayClientOpenMode::ALL {
                                            let enabled =
                                                os_ok || m != crate::studio_ui::PlayClientOpenMode::OsWindow;
                                            if ui
                                                .add_enabled(
                                                    enabled,
                                                    egui::Button::selectable(cur_open_mode == m, m.label()),
                                                )
                                                .clicked()
                                            {
                                                set_open_mode = Some(m);
                                                ui.close();
                                            }
                                        }
                                    },
                                );
                            }
                        })
                        .response;
                    self.ui_rects.insert("test.client_server", combo_resp.rect);
                    if focus_server {
                        if multi_window {
                            if let Some(p) = self.game.play.as_mut() {
                                p.focused_client = None;
                                p.inspected_client = None;
                            }
                            self.switch_to_viewport = true;
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                        } else if showing != Side::Server {
                            self.show_play_side(Side::Server);
                        }
                    } else if let Some(idx) = focus_client {
                        if multi_window {
                            if let Some(p) = self.game.play.as_mut() {
                                if let Some(w) = p.client_windows.get_mut(idx) {
                                    w.open = true;
                                    w.focus_requested = true;
                                }
                                p.focused_client = Some(idx);
                            }
                        } else {
                            self.show_play_client(idx);
                        }
                    }
                    if toggle_server_hq {
                        if let Some(p) = self.game.play.as_mut() {
                            p.server_full_quality = !p.server_full_quality;
                        }
                    }
                    if let Some(idx) = toggle_client_hq {
                        if let Some(w) = self
                            .game
                            .play
                            .as_mut()
                            .and_then(|p| p.client_windows.get_mut(idx))
                        {
                            w.full_quality = !w.full_quality;
                        }
                    }
                    if let Some(hq_def) = toggle_default_hq {
                        self.ui.play_clients_default_hq = hq_def;
                        self.ui.layout_dirty = true;
                        if let Some(p) = self.game.play.as_mut() {
                            p.default_full_quality = hq_def;
                        }
                    }
                    if let Some(m) = set_open_mode {
                        self.ui.play_client_open_mode = m;
                        self.ui.layout_dirty = true;
                    }
                    if let Some(idx) = disconnect_client {
                        self.remove_play_client(idx);
                    }
                    if add_client {
                        if let Some(new_idx) = self.add_play_client() {
                            if let Some(w) = self
                                .game
                                .play
                                .as_mut()
                                .and_then(|p| p.client_windows.get_mut(new_idx))
                            {
                                w.open = true;
                                w.focus_requested = true;
                            }
                        }
                    }
                } else {
                    let is_server = showing == Side::Server;
                    let label = if is_server { "Server" } else { "Client" };
                    let fill = if is_server {
                        Color32::from_rgb(38, 128, 72)
                    } else {
                        theme::panel_alt()
                    };
                    let tip = if is_server {
                        "Current: Server — click to switch to Client (edits here update physics and replicate to Client)"
                    } else {
                        "Current: Client — click to switch to Server (edits on Server update physics and replicate to Client)"
                    };
                    let btn = egui::Button::new(
                        egui::RichText::new(format!("Current: {label}")).size(11.5).color(theme::text()),
                    )
                    .fill(fill)
                    .corner_radius(4.0);
                    let resp = ui.add_sized([92.0, 22.0], btn).on_hover_text(tip);
                    self.ui_rects.insert("test.client_server", resp.rect);
                    if resp.clicked() {
                        let next = if is_server { Side::Client } else { Side::Server };
                        self.show_play_side(next);
                    }
                }
            }
            if self.ui.space.compact && ui.available_width() < 350.0 {
                let button = top_icon(ui, "adjustments-horizontal", theme::text(), true).on_hover_text("Device controls");
                egui::Popup::menu(&button).show(|ui| {
                    ui.horizontal(|ui| self.device_controls(ui));
                });
            } else {
                self.device_controls(ui);
            }
            left_end = ui.cursor().min.x;

            // Compact Assistant / File Sync / MCP (and then Collaborate) the moment
            // the right controls start touching the full middle ribbon tabs.
            let (_, _, tabs_full_w) = measure_ribbon_tabs(ui);
            let tabs_slot_need = tabs_full_w + 24.0; // gap_l (12) + tabs + '+' + gap_r (8) + small cushion
            let right_full_w = self.right_controls_width(ui, false, false);
            let right_compact_extras_w = self.right_controls_width(ui, true, false);
            let remaining = (ui.max_rect().max.x - left_end).max(0.0);
            let compact_extras = remaining < tabs_slot_need + right_full_w;
            let compact_collab = compact_extras && remaining < tabs_slot_need + right_compact_extras_w;

            let right_resp = ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Clip the right strip so it can never paint over the left controls on extreme narrow widths.
                let mut rclip = ui.clip_rect();
                rclip.min.x = rclip.min.x.max(left_end + 4.0);
                ui.set_clip_rect(rclip);
                ui.spacing_mut().item_spacing = egui::vec2(
                    if compact_collab {
                        2.0
                    } else if compact_extras {
                        4.0
                    } else {
                        6.0
                    },
                    0.0,
                );
                // The account: a round button and its menu (Add Account, Log Out).
                let (r, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                if let Some(id) = self.game.account.user_id() {
                    let name = self.game.account.profile().map(|p| p.name.as_str()).unwrap_or("");
                    self.game.account.paint_head(ui, r, id, name);
                    if resp.hovered() {
                        ui.painter().circle_stroke(r.center(), 12.0, egui::Stroke::new(1.5, theme::accent()));
                    }
                } else {
                    ui.painter().circle_filled(r.center(), 12.0, theme::panel_alt());
                    rustudio_engine::ti::paint(ui.painter(), r.shrink(5.0), "user", theme::text());
                }
                self.ui_rects.insert("account", r);
                let resp = resp.on_hover_text(self.game.account.status_short());
                if resp.clicked() {
                    self.game.account.open = !self.game.account.open;
                    self.game.account.adding = false;
                }
                // Keep room for the active tab and overflow picker in portrait.
                if self.ui.space.compact && remaining < 320.0 {
                    let button = top_icon(ui, "apps", theme::text(), true).on_hover_text("More tools");
                    right_start = button.rect.left();
                    egui::Popup::menu(&button).show(|ui| {
                        ui.horizontal(|ui| self.extra_controls(ui, true, true));
                    });
                    return;
                }
                self.extra_controls(ui, compact_collab, compact_extras);
                right_start = ["assistant.button", "filesync.button", "mcp.button", "account"]
                    .iter()
                    .filter_map(|k| self.ui_rects.get(*k).map(|r| r.min.x))
                    .fold(ui.max_rect().max.x, f32::min);
            });
            let _ = right_resp;
        });

        let row1_rect = row1_resp.response.rect;
        let gap_l = if right_start - left_end < 60.0 { 4.0 } else { 12.0 };
        let gap_r = if right_start - left_end < 60.0 { 4.0 } else { 8.0 };
        let slot_left = left_end + gap_l;
        let slot_right = (right_start - gap_r).max(slot_left);
        self.paint_ribbon_tabs_studio(ui, row1_rect, slot_left, slot_right);
    }

    fn device_controls(&mut self, ui: &mut egui::Ui) {
        // Device Simulator (Test > Device Simulator; greyed during Play).
        let (en, on) = self.action_state("device_simulator");
        let color = if on == Some(true) { theme::accent() } else { theme::text() };
        let resp = top_icon(ui, "device-mobile", color, en).on_hover_text("Device Simulator");
        self.ui_rects.insert("test.device_simulator", resp.rect);
        if en && resp.clicked() {
            self.run_action("device_simulator");
        }
        let mob_on = rustudio_core::rustudio_settings::mobile_ui();
        if top_icon(
            ui,
            "device-tablet",
            if mob_on { theme::accent() } else { theme::text() },
            true,
        )
        .on_hover_text("Toggle Touch / Mobile Studio UI")
        .clicked()
        {
            rustudio_core::rustudio_settings::set_mobile_ui(!mob_on);
        }
        let fly_on = rustudio_core::rustudio_settings::desktop_fly_pad();
        let fly_resp = top_icon(
            ui,
            "device-gamepad-2",
            if fly_on || self.mobile_ui.desktop_fly_customize { theme::accent() } else { theme::text() },
            true,
        )
        .on_hover_text("Movement Gizmos");
        self.ui_rects.insert("test.fly_pad", fly_resp.rect);
        if rustudio_core::rustudio_settings::touch_device() {
            egui::Popup::menu(&fly_resp).show(|ui| {
                ui.spacing_mut().interact_size.y = 30.0;
                if ui.selectable_label(fly_on, "Show Movement Gizmos").clicked() {
                    self.ui_action(ui.ctx(), "fly_pad");
                }
                if ui.button("Customize Movement Gizmos…").clicked() {
                    self.ui_action(ui.ctx(), "customize_fly_pad");
                }
            });
        } else if fly_resp.clicked() {
            self.ui_action(ui.ctx(), "fly_pad");
        } else if fly_resp.secondary_clicked() {
            self.ui_action(ui.ctx(), "customize_fly_pad");
        }
        if crate::viewport_fullscreen::supported() {
            let (enabled, active) = self.action_state("full_screen");
            let color = if active == Some(true) { theme::accent() } else { theme::text() };
            let shortcut = self.ui.shortcuts.effective_shortcut("full_screen");
            let tip = if shortcut.is_empty() { "Viewport Fullscreen".to_owned() } else { format!("Viewport Fullscreen ({shortcut})") };
            let resp = top_icon(ui, "maximize", color, enabled).on_hover_text(tip);
            self.ui_rects.insert("test.viewport_fullscreen", resp.rect);
            if enabled && resp.clicked() {
                self.ui_action(ui.ctx(), "full_screen");
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let pl_on = rustudio_core::rustudio_settings::pointer_lock();
            let pl_resp = top_icon(
                ui,
                if pl_on { "pointer-pin" } else { "pointer-off" },
                if pl_on { theme::accent() } else { theme::text() },
                true,
            )
            .on_hover_text(if pl_on {
                "Pointer Lock: On — locks cursor when orbiting camera, Shift Lock, or First Person (click to turn off)"
            } else {
                "Pointer Lock: Off — free cursor orbit without browser lock banner (click to turn on)"
            });
            self.ui_rects.insert("test.pointer_lock", pl_resp.rect);
            if pl_resp.clicked() {
                let next = !pl_on;
                rustudio_core::rustudio_settings::set_pointer_lock(next);
                if !next {
                    rustudio_core::studio_vfs::set_pointer_lock(false);
                }
            }
        }
    }

    fn extra_controls(&mut self, ui: &mut egui::Ui, compact_collab: bool, compact_extras: bool) {
        top_icon(ui, "bell", theme::text(), false).on_hover_text("Notifications: not in rustudio yet");
        let tc = match (&self.game.doc.cloud, &self.cloud.status) {
            (Some(o), Some((u, s))) if *u == o.universe_id => s.describe(),
            _ => "Open Collaborate & Live Collaborators".into(),
        };
        let peer_count = self.live_peer_infos().into_iter().filter(|p| !p.is_self).count();
        let users_resp = top_icon(ui, "users-group", theme::text(), true).on_hover_text(tc);
        if peer_count > 0 {
            let badge_c = egui::pos2(users_resp.rect.max.x - 3.0, users_resp.rect.min.y + 4.0);
            ui.painter().circle_filled(badge_c, 4.0, egui::Color32::from_rgb(78, 201, 120));
        }
        if users_resp.clicked() {
            self.cloud.live_collaborators_open = true;
        }
        top_icon(ui, "share", theme::text(), false).on_hover_text("Share: not in rustudio yet");
        if compact_collab {
            let (cr, cresp) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
            let bg = if self.cloud.live_collaborators_open {
                theme::active_tab()
            } else if cresp.hovered() {
                theme::hover_bg()
            } else {
                theme::panel_alt()
            };
            ui.painter().rect_filled(cr, 4.0, bg);
            ui.painter().rect_stroke(
                cr,
                4.0,
                egui::Stroke::new(1.0, theme::divider()),
                egui::StrokeKind::Inside,
            );
            rustudio_engine::ti::paint(
                ui.painter(),
                Rect::from_center_size(cr.center(), Vec2::splat(14.0)),
                "user-plus",
                theme::text(),
            );
            self.ui_rects.insert("collab.button", cr);
            if cresp.on_hover_text("Collaborate").clicked() {
                self.cloud.live_collaborators_open = true;
            }
        } else {
            let cresp = ui.button("Collaborate");
            self.ui_rects.insert("collab.button", cresp.rect);
            if cresp.clicked() {
                self.cloud.live_collaborators_open = true;
            }
        }
        // (right to left: the MCP button sits left of Collaborate)
        self.mcp_top_button(ui, compact_extras);
        // (and File Sync left of MCP)
        self.file_sync_top_button(ui, compact_extras);
        // (and Roblox AI Assistant left of File Sync)
        self.assistant_top_button(ui, compact_extras);
    }

    fn ribbon_tools(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let roblox_draggers = self
            .builtin_tools
            .use_roblox(rustudio_core::rustudio_settings::BuiltinTool::Draggers);
        for (icon, label, a, tool) in [
            ("pointer", "Select", "tool_select", Tool::Select),
            ("arrows-move", "Move", "tool_move", Tool::Move),
            ("resize", "Scale", "tool_scale", Tool::Scale),
            ("rotate-clockwise-2", "Rotate", "tool_rotate", Tool::Rotate),
        ] {
            let on = if roblox_draggers {
                self.action_state(a).1 == Some(true)
            } else {
                self.tool == tool
            };
            let r = self.rb(ui, icon, label, a, on, act);
            self.ui_rects.insert(tool_key(tool), r);
            self.hud.toolbar_buttons += 1;
        }
        self.rb(ui, "transform", "Transform", "transform", self.tool == Tool::Transform, act);
        divider(ui);
        self.movement_mode_button(ui);
        if icons_only(ui) {
            let snap = ribbon_button(ui, "grid-3x3", "Snapping", self.game.snap_move || self.game.snap_rotate, true);
            egui::Popup::menu(&snap)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| self.snap_widget(ui));
        } else {
            self.snap_widget(ui);
        }
        divider(ui);
    }

    /// The selected ribbon tab's buttons, grouped with dividers like Studio's.
    /// Scrolls smoothly via touch/pointer drag (with fling inertia), mouse wheel /
    /// trackpad, or the edge overflow chevrons when narrower than the tab's buttons.
    pub fn studio_ribbon(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut act: Option<String> = None;
        if self.ui.tab != RibbonTab::Plugins {
            self.plugins_tab_hidden();
        }
        let scroll_id = egui::Id::new("studio_ribbon_scroll_state");
        let mut state: RibbonScrollState = ctx.data_mut(|d| d.get_temp(scroll_id).unwrap_or_default());
        if state.last_tab != Some(self.ui.tab) {
            state = RibbonScrollState {
                last_tab: Some(self.ui.tab),
                ..Default::default()
            };
        }

        let strip_h = if self.ui.space.icons_only() { ICON_STRIP } else { 50.0 };
        let strip_rect = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), strip_h));
        self.hud.ribbon_rect = Some(strip_rect);
        self.hud.ribbon_layer = Some(ui.layer_id());

        let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.1);
        let max_scroll = (state.content_w - strip_rect.width()).max(0.0);

        // Register a background drag-only interaction BEFORE adding ribbon buttons
        // so child buttons keep `Sense::click()` priority for taps/clicks and
        // `DragValue` (snap controls) keeps `Sense::DRAG` priority, while swiping
        // anywhere else on an overflowing ribbon scrolls it cleanly.
        let drag_resp = if max_scroll > 1.0 {
            Some(ui.interact(strip_rect, egui::Id::new("studio_ribbon_drag"), Sense::DRAG))
        } else {
            state.dragging = false;
            state.drag_accum = Vec2::ZERO;
            state.vel_x = 0.0;
            state.target_x = None;
            None
        };

        if drag_resp.as_ref().is_some_and(|r| r.drag_started()) {
            state.vel_x = 0.0;
            state.target_x = None;
            state.dragging = false;
            state.drag_accum = Vec2::ZERO;
        }
        if drag_resp.as_ref().is_some_and(|r| r.dragged()) {
            let (delta, decided) = ui.input(|i| (i.pointer.delta(), i.pointer.is_decidedly_dragging()));
            if !state.dragging {
                state.drag_accum += delta;
                if decided
                    && state.drag_accum.x.abs() > 0.5
                    && state.drag_accum.x.abs() >= state.drag_accum.y.abs() * 0.5
                {
                    state.dragging = true;
                    state.scroll_x -= state.drag_accum.x;
                    state.drag_accum = Vec2::ZERO;
                    state.target_x = None;
                    state.vel_x = 0.0;
                }
            } else {
                state.scroll_x -= delta.x;
                state.target_x = None;
                if delta.x.abs() > 0.01 {
                    let inst_v = (-delta.x / dt).clamp(-2800.0, 2800.0);
                    state.vel_x = state.vel_x * 0.45 + inst_v * 0.55;
                } else {
                    state.vel_x *= 0.6;
                }
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
        } else {
            if drag_resp.as_ref().is_some_and(|r| r.drag_stopped()) {
                if !state.dragging || state.vel_x.abs() < 60.0 {
                    state.vel_x = 0.0;
                }
                state.dragging = false;
                state.drag_accum = Vec2::ZERO;
            } else if state.dragging {
                state.dragging = false;
                state.drag_accum = Vec2::ZERO;
            }

            if max_scroll > 1.0 && ui.rect_contains_pointer(strip_rect) {
                let wheel_delta = ui.input(|i| {
                    let s = i.smooth_scroll_delta;
                    if s.x.abs() > 0.1 { s.x } else { s.y }
                });
                if wheel_delta.abs() > 0.1 {
                    state.scroll_x -= wheel_delta;
                    state.vel_x = 0.0;
                    state.target_x = None;
                }
            }

            if let Some(target) = state.target_x {
                let clamped_target = target.clamp(0.0, max_scroll);
                let diff = clamped_target - state.scroll_x;
                if diff.abs() < 0.75 {
                    state.scroll_x = clamped_target;
                    state.target_x = None;
                } else {
                    let t = 1.0 - (-16.0 * dt).exp();
                    state.scroll_x += diff * t;
                    ctx.request_repaint();
                }
            } else if state.vel_x.abs() > 20.0 {
                state.scroll_x += state.vel_x * dt;
                state.vel_x *= (-5.2 * dt).exp();
                if state.scroll_x <= 0.0 || state.scroll_x >= max_scroll || state.vel_x.abs() <= 20.0 {
                    state.vel_x = 0.0;
                } else {
                    ctx.request_repaint();
                }
            }
        }
        state.scroll_x = state.scroll_x.clamp(0.0, max_scroll);
        let scroll_x = state.scroll_x;

        let content_rect = Rect::from_min_size(
            egui::pos2(strip_rect.min.x - scroll_x, strip_rect.min.y),
            Vec2::new(100_000.0, strip_h),
        );
        let mut ribbon_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(content_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center))
                .id_salt(("studio_ribbon_inner", self.ui.tab)),
        );
        ribbon_ui.set_clip_rect(strip_rect);
        ribbon_ui.spacing_mut().item_spacing = egui::vec2(2.0, 0.0);

        let a = &mut act;
        let ui_inner = &mut ribbon_ui;
        {
            let ui = ui_inner;
            match self.ui.tab {
                RibbonTab::Home => {
                    self.ribbon_tools(ui, a);
                    self.part_button(ui, a);
                    let terrain_on = self.action_state("terrain_editor").1 == Some(true);
                    self.rb(ui, "mountain", "Terrain", "terrain_editor", terrain_on, a);
                    let char_on = self.action_state("character").1 == Some(true);
                    let r = self.rb(ui, "user-plus", "Character", "character", char_on, a);
                    self.ui_rects.insert("home.character", r);
                    self.rb(ui, "app-window", "GUI", "gui", false, a);
                    self.rb(ui, "file-code", "Script", "script", false, a);
                    self.import_button(ui, a);
                    divider(ui);
                    self.material_quick_button(ui, a);
                    self.color_quick_button(ui);
                    self.group_button(ui, a);
                    self.lock_button(ui, a);
                    let anchored = self.action_state("anchor").1 == Some(true);
                    let r = self.rb(ui, "anchor", "Anchor", "anchor", anchored, a);
                    self.ui_rects.insert("home.anchor", r);
                    divider(ui);
                    let e = self.ui.panels_open.contains("Explorer");
                    self.rb(ui, "list-tree", "Explorer", "panel_explorer", e, a);
                    let p = self.ui.panels_open.contains("Properties");
                    self.rb(ui, "list-details", "Properties", "panel_properties", p, a);
                    let tb_on = self.action_state("toolbox").1 == Some(true);
                    self.rb(ui, "tools", "Toolbox", "toolbox", tb_on, a);
                    let am_on = self.action_state("asset_manager").1 == Some(true);
                    self.rb(ui, "folders", "Assets", "asset_manager", am_on, a);
                    divider(ui);
                    self.rb(ui, "settings", "Settings", "experience_settings", self.cloud.settings_open, a);
                }
                RibbonTab::Model => {
                    self.ribbon_tools(ui, a);
                    let pivot_on = self.action_state("pivot").1 == Some(true);
                    self.rb(ui, "focus-centered", "Pivot", "pivot", pivot_on, a);
                    self.rb(ui, "restore", "Reset", "pivot_reset", false, a);
                    divider(ui);
                    self.part_button(ui, a);
                    let fx = ["ParticleEmitter", "Beam", "Trail", "Fire", "Smoke", "Sparkles", "Highlight"];
                    self.class_menu_button(ui, "sparkles", "Effect", "effect", &fx, a);
                    divider(ui);
                    self.attachment_button(ui, a);
                    self.constraint_button(ui, a);
                    let weld_on = self.action_state("weld").1 == Some(true);
                    let r = self.rb(ui, "link-plus", "Weld", "weld", weld_on, a);
                    self.ui_rects.insert("model.weld", r);
                    self.rb(ui, "eye", "Details", "constraint_details", self.show_constraint_details, a);
                    self.rb(ui, "link", "Welds", "show_welds", self.show_welds, a);
                    self.rb(ui, "stack-2", "On Top", "draw_constraints_on_top", self.draw_constraints_on_top, a);
                    divider(ui);
                    self.material_quick_button(ui, a);
                    self.color_quick_button(ui);
                    self.rb(ui, "photo", "Texture", "texture_tool", false, a);
                    self.group_button(ui, a);
                    self.lock_button(ui, a);
                    let anchored = self.action_state("anchor").1 == Some(true);
                    self.rb(ui, "anchor", "Anchor", "anchor", anchored, a);
                    divider(ui);
                    let align_on = self.action_state("align").1 == Some(true);
                    self.rb(ui, "layout-align-center", "Align", "align", align_on, a);
                    divider(ui);
                    self.rb(ui, "squares-diagonal", "Union", "union", false, a);
                    self.rb(ui, "squares-selected", "Intersect", "intersect", false, a);
                    self.rb(ui, "square-minus", "Negate", "negate", false, a);
                    self.rb(ui, "squares", "Separate", "separate", false, a);
                }
                RibbonTab::Avatar => {
                    self.ribbon_tools(ui, a);
                    let open = self.ui.panels_open.contains("Avatar Settings");
                    let r = self.rb(ui, "user-cog", "Settings", "avatar_settings", open, a);
                    self.ui_rects.insert("avatar.settings", r);
                    divider(ui);
                    let char_on = self.action_state("character").1 == Some(true);
                    let r = self.rb(ui, "user-plus", "Character", "character", char_on, a);
                    self.ui_rects.insert("avatar.character", r);
                    let setup_on = self.action_state("avatar_setup").1 == Some(true);
                    self.rb(ui, "accessible", "Setup", "avatar_setup", setup_on, a);
                    self.rb(ui, "hanger", "Accessory", "accessory_editor", false, a);
                    self.rb(ui, "shirt", "Adaptive…", "adaptive", false, a);
                    self.rb(ui, "checklist", "UGC Validati…", "ugc_validation", false, a);
                    divider(ui);
                    let bee_on = self.action_state("bee_animate").1 == Some(true);
                    self.rb(ui, "rs-bee-animate", "Clip Editor+", "bee_animate", bee_on, a);
                    self.rb(ui, "chart-line", "Graph Editor", "graph_editor", false, a);
                }
                RibbonTab::Ui => {
                    self.rb(ui, "app-window", "GUI", "gui", false, a);
                    self.rb_class(ui, "square", "Frame", "ui_frame", "Frame", a);
                    self.rb_class(ui, "typography", "Label", "ui_label", "TextLabel", a);
                    self.rb_class(ui, "forms", "Input", "ui_input", "TextBox", a);
                    let ap = ["UICorner", "UIStroke", "UIGradient", "UIPadding", "UIScale"];
                    self.class_menu_button(ui, "border-corner-rounded", "Appearance", "ui_appearance", &ap, a);
                    let la = ["UIListLayout", "UIGridLayout", "UIPageLayout", "UITableLayout", "UIFlexItem"];
                    self.class_menu_button(ui, "layout-list", "Layout", "ui_layout", &la, a);
                    let co = ["UIAspectRatioConstraint", "UISizeConstraint", "UITextSizeConstraint"];
                    self.class_menu_button(ui, "aspect-ratio", "Constraint", "ui_constraint", &co, a);
                    divider(ui);
                    let style_on = self.action_state("style_editor").1 == Some(true);
                    self.rb(ui, "brush", "Style Editor", "style_editor", style_on, a);
                    let slice_on = self.action_state("nine_slice_editor").1 == Some(true);
                    self.rb(ui, "border-all", "9-Slice", "nine_slice_editor", slice_on, a);
                    let path_on = self.action_state("path_editor").1 == Some(true);
                    self.rb(ui, "vector-bezier", "Path2D", "path_editor", path_on, a);
                    let tex_on = self.action_state("texture_viewer").1 == Some(true);
                    self.rb(ui, "photo-search", "Textures", "texture_viewer", tex_on, a);
                }
                RibbonTab::Script => {
                    self.rb(ui, "chevron-left", "Back", "script_back", false, a);
                    self.rb(ui, "chevron-right", "Fwd", "script_fwd", false, a);
                    divider(ui);
                    self.rb(ui, "file-code", "Script", "script", false, a);
                    divider(ui);
                    self.rb(ui, "indent-increase", "Format", "format_document", false, a);
                    self.rb(ui, "search", "Find", "find_in_place", false, a);
                    self.rb(ui, "list-numbers", "Go to Line", "goto_line", false, a);
                    divider(ui);
                    let cmd_on = self.action_state("command_bar").1 == Some(true);
                    self.rb(ui, "terminal-2", "Command", "command_bar", cmd_on, a);
                    let o = self.ui.panels_open.contains("Output");
                    self.rb(ui, "terminal", "Output", "panel_output", o, a);
                    divider(ui);
                    self.rb(ui, "point", "Breakpoints", "breakpoints", false, a);
                    self.rb(ui, "stack-2", "Call Stack", "call_stack", false, a);
                    self.rb(ui, "eye", "Watch", "watch", false, a);
                    divider(ui);
                    self.rb(ui, "chart-bar", "Analysis", "script_analysis", false, a);
                    self.rb(ui, "activity", "Script Activity", "script_activity", false, a);
                    let bc = self.ui.panels_open.contains("Bytecode");
                    self.rb(ui, "binary", "Bytecode", "panel_bytecode", bc, a);
                }
                // Only plugin toolbars, as Studio's (Manage Plugins and
                // Plugins Folder are in the Plugins menu): src/plugin_host/ui_ribbon.rs.
                RibbonTab::Plugins => self.plugins_ribbon(ui),
            }

            // Programmable addon ribbon toolbar buttons registered for this tab (or "all").
            let tab_key = match self.ui.tab {
                RibbonTab::Home => "home",
                RibbonTab::Model => "model",
                RibbonTab::Avatar => "avatar",
                RibbonTab::Ui => "ui",
                RibbonTab::Script => "script",
                RibbonTab::Plugins => "plugins",
            };
            let addon_btns = self.ui.addon_host.toolbar_buttons_for_tab(tab_key);
            if !addon_btns.is_empty() {
                divider(ui);
                for btn in addon_btns {
                    let is_active = btn.active
                        || btn
                            .panel_full_id
                            .as_deref()
                            .is_some_and(|pid| self.ui.open_addon_panels.contains(pid));
                    let resp = ribbon_button_tinted(
                        ui,
                        &btn.icon,
                        btn.color,
                        &btn.label,
                        is_active,
                        btn.enabled,
                    );
                    let tip = if btn.tooltip.is_empty() {
                        format!("{} ({})", btn.label, btn.addon_name)
                    } else {
                        format!("{} — {}", btn.tooltip, btn.addon_name)
                    };
                    if resp.on_hover_text(tip).clicked() && btn.enabled {
                        *a = Some(format!("addon_toolbar:{}", btn.full_id));
                    }
                }
            }
        }
        let content_w = ribbon_ui.min_rect().width();
        let next_max_scroll = (content_w - strip_rect.width()).max(0.0);
        state.content_w = content_w;
        state.scroll_x = state.scroll_x.clamp(0.0, next_max_scroll);

        self.ui_rects.remove("ribbon.scroll_left");
        self.ui_rects.remove("ribbon.scroll_right");
        if next_max_scroll > 1.0 && strip_rect.width() > 48.0 {
            let can_left = state.scroll_x > 1.0;
            let can_right = state.scroll_x < next_max_scroll - 1.0;
            let btn_w = 22.0_f32.min(strip_rect.width() * 0.12);
            let fade_w = 24.0_f32.min(strip_rect.width() * 0.14);
            let step = (strip_rect.width() * 0.65).max(160.0);
            let panel_bg = theme::panel();
            let p = ui.painter_at(strip_rect);

            if can_left {
                let solid_r = Rect::from_min_max(
                    strip_rect.min,
                    egui::pos2(strip_rect.min.x + btn_w, strip_rect.max.y),
                );
                let fade_r = Rect::from_min_max(
                    egui::pos2(solid_r.max.x, strip_rect.min.y),
                    egui::pos2((solid_r.max.x + fade_w).min(strip_rect.max.x), strip_rect.max.y),
                );
                p.rect_filled(solid_r, 0.0, panel_bg);
                paint_left_fade(&p, fade_r, panel_bg);
                let resp = ui
                    .interact(solid_r, egui::Id::new("studio_ribbon_scroll_left"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let pill_r = solid_r.shrink2(Vec2::new(2.0, 8.0));
                if resp.is_pointer_button_down_on() {
                    p.rect_filled(pill_r, 4.0, theme::active_tab());
                } else if resp.hovered() {
                    p.rect_filled(pill_r, 4.0, theme::hover_bg());
                }
                let col = if resp.hovered() || resp.is_pointer_button_down_on() {
                    theme::text()
                } else {
                    theme::text().gamma_multiply(0.8)
                };
                rustudio_engine::ti::paint(
                    &p,
                    Rect::from_center_size(solid_r.center(), Vec2::splat(14.0)),
                    "chevron-left",
                    col,
                );
                self.ui_rects.insert("ribbon.scroll_left", solid_r);
                if resp.clicked() {
                    state.vel_x = 0.0;
                    state.target_x = Some((state.scroll_x - step).max(0.0));
                    ctx.request_repaint();
                }
            }

            if can_right {
                let solid_r = Rect::from_min_max(
                    egui::pos2(strip_rect.max.x - btn_w, strip_rect.min.y),
                    strip_rect.max,
                );
                let fade_r = Rect::from_min_max(
                    egui::pos2((solid_r.min.x - fade_w).max(strip_rect.min.x), strip_rect.min.y),
                    egui::pos2(solid_r.min.x, strip_rect.max.y),
                );
                p.rect_filled(solid_r, 0.0, panel_bg);
                paint_right_fade(&p, fade_r, panel_bg);
                let resp = ui
                    .interact(solid_r, egui::Id::new("studio_ribbon_scroll_right"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let pill_r = solid_r.shrink2(Vec2::new(2.0, 8.0));
                if resp.is_pointer_button_down_on() {
                    p.rect_filled(pill_r, 4.0, theme::active_tab());
                } else if resp.hovered() {
                    p.rect_filled(pill_r, 4.0, theme::hover_bg());
                }
                let col = if resp.hovered() || resp.is_pointer_button_down_on() {
                    theme::text()
                } else {
                    theme::text().gamma_multiply(0.8)
                };
                rustudio_engine::ti::paint(
                    &p,
                    Rect::from_center_size(solid_r.center(), Vec2::splat(14.0)),
                    "chevron-right",
                    col,
                );
                self.ui_rects.insert("ribbon.scroll_right", solid_r);
                if resp.clicked() {
                    state.vel_x = 0.0;
                    state.target_x = Some((state.scroll_x + step).min(next_max_scroll));
                    ctx.request_repaint();
                }
            }
        }

        ctx.data_mut(|d| {
            d.insert_temp(scroll_id, state);
        });
        ui.advance_cursor_after_rect(strip_rect);
        self.ribbon_color_popup(&ctx);
        if let Some(a) = act {
            if let Some(btn_id) = a.strip_prefix("addon_toolbar:") {
                if let Some(panel_id) = self.ui.addon_host.invoke_toolbar_button(btn_id) {
                    let tab = crate::app::Tab::Addon(crate::addons::intern_panel_id(&panel_id));
                    self.ui.panel_requests.push((tab, None));
                }
                self.apply_addon_doc_commands();
            } else {
                self.ui_action(&ctx, &a);
            }
        }
    }

    /// Studio PNG icon URI when `action` is currently backed by a Roblox
    /// built-in plugin (so Home/Model/Avatar/UI draw Studio's real PNG icon
    /// with the Tabler icon as fallback, never a diamond placeholder).
    fn action_plugin_icon(&self, action: &str) -> Option<String> {
        use rustudio_core::rustudio_settings::BuiltinTool;
        if !self.builtin_tools.plugins_enabled {
            return None;
        }
        let btn = match action {
            "toolbox" if self.builtin_tools.use_roblox(BuiltinTool::Toolbox) => {
                self.builtin_plugin_button("Toolbox", None, None)
            }
            "terrain_editor" if self.builtin_tools.use_roblox(BuiltinTool::TerrainEditor) => {
                self.builtin_plugin_button("TerrainEditor", None, None)
            }
            "character" if self.builtin_tools.use_roblox(BuiltinTool::RigBuilder) => {
                self.builtin_plugin_button("RigGenerator", None, None)
            }
            "material" if self.builtin_tools.use_roblox(BuiltinTool::MaterialPicker) => {
                self.builtin_plugin_button("MaterialPicker", None, None)
            }
            "tool_select" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("SelectDragger", None, None)
            }
            "tool_move" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("MoveDragger", None, None)
            }
            "tool_scale" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("ScaleDragger", None, None)
            }
            "tool_rotate" if self.builtin_tools.use_roblox(BuiltinTool::Draggers) => {
                self.builtin_plugin_button("RotateDragger", None, None)
            }
            "import_3d" => self.builtin_plugin_button("AssetImporter", Some("Mesh Importer"), Some("Import")),
            "pivot" => self.builtin_plugin_button("PivotEditor", Some("Pivot"), Some("EditPivot")),
            "pivot_reset" => self.builtin_plugin_button("PivotEditor", Some("Pivot"), Some("ClearPivot")),
            "attachment" => self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")),
            "weld" => self.builtin_plugin_button("ConstraintTool", Some("WeldConstraint"), Some("Place")),
            "align" => self.builtin_plugin_button("AlignmentTool", Some("Alignment"), Some("AlignTool")),
            "avatar_setup" => self.builtin_plugin_button("AvatarCompatibilityPreviewer", Some("AvatarPreviewer"), Some("previewAvatar")),
            "clip_editor" if self.builtin_tools.use_roblox(BuiltinTool::AnimationEditor) => {
                self.builtin_plugin_button("AnimationClipEditor", Some("Animations"), Some("Animation Editor"))
            }
            "style_editor" => self.builtin_plugin_button("StyleEditor", Some("StyleEditor"), Some("StyleEditorToolbarButton")),
            _ => None,
        }?;
        (!btn.icon.trim().is_empty()).then(|| btn.icon.clone())
    }

    /// Ribbon button that paints a Studio PNG icon (when available) over the
    /// standard ribbon cell, falling back to the Tabler icon while loading or
    /// when Studio textures aren't present.
    fn rb_icon(
        &mut self,
        ui: &mut egui::Ui,
        fallback_icon: &str,
        studio_action: Option<&str>,
        plugin_icon: Option<&str>,
        label: &str,
        active: bool,
        enabled: bool,
    ) -> egui::Response {
        self.rb_icon_impl(ui, fallback_icon, studio_action, plugin_icon, label, active, enabled, false)
    }

    /// Variant of [`Self::rb_icon`] that shifts the icon slightly left to
    /// accommodate a dropdown chevron on the right.
    fn rb_icon_dropdown(
        &mut self,
        ui: &mut egui::Ui,
        fallback_icon: &str,
        studio_action: Option<&str>,
        plugin_icon: Option<&str>,
        label: &str,
        active: bool,
        enabled: bool,
    ) -> egui::Response {
        self.rb_icon_impl(ui, fallback_icon, studio_action, plugin_icon, label, active, enabled, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn rb_icon_impl(
        &mut self,
        ui: &mut egui::Ui,
        fallback_icon: &str,
        studio_action: Option<&str>,
        plugin_icon: Option<&str>,
        label: &str,
        active: bool,
        enabled: bool,
        has_dropdown: bool,
    ) -> egui::Response {
        let font = egui::FontId::proportional(11.5);
        let tw = ui.fonts_mut(|f| f.layout_no_wrap(label.into(), font.clone(), theme::text()).size().x);
        let min_w = if has_dropdown { 54.0 } else { 48.0 };
        let compact = icons_only(ui);
        let w = if compact { if has_dropdown { 44.0 } else { 36.0 } } else { (tw + 10.0).max(min_w) };
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, if compact { ICON_STRIP } else { 50.0 }), sense);
        let ctx = ui.ctx().clone();
        let p = ui.painter().clone();
        let shift_x = if has_dropdown { RIBBON_DROPDOWN_ICON_SHIFT_X } else { 0.0 };
        let icon_r = Rect::from_center_size(r.center() - Vec2::new(shift_x, if compact { 0.0 } else { 8.0 }), Vec2::splat(if compact { 21.0 } else { 24.0 }));
        if active {
            let active_bg = if theme::is_dark() {
                theme::active_tab().gamma_multiply(1.5)
            } else {
                theme::select_bg()
            };
            let expand = if has_dropdown { 4.5 } else { 5.0 };
            p.rect_filled(icon_r.expand(expand), 4.0, active_bg);
        } else if enabled && resp.hovered() {
            p.rect_filled(r, 4.0, theme::hover_bg());
        }
        let col = if !enabled {
            theme::text_dim().gamma_multiply(0.8)
        } else if active {
            if theme::is_dark() {
                theme::selection_text()
            } else {
                theme::text()
            }
        } else {
            theme::text()
        };
        let tint = if enabled { Color32::WHITE } else { Color32::WHITE.gamma_multiply(0.45) };
        let painted = studio_action
            .is_some_and(|act| crate::addons::paint_studio_ribbon_icon(&p, icon_r, act, tint))
            || plugin_icon.is_some_and(|uri| self.paint_builtin_icon(&ctx, &p, icon_r, uri, tint));
        if !painted {
            let icon_color = ribbon_icon_color(fallback_icon);
            let icon_color = if enabled { icon_color } else { icon_color.gamma_multiply(0.55) };
            let icon_r = if fallback_icon == "rs-bee-animate" {
                Rect::from_center_size(icon_r.center(), Vec2::new(icon_r.height() * 1.5, icon_r.height()))
            } else {
                icon_r
            };
            rustudio_engine::ti::paint(&p, icon_r, fallback_icon, icon_color);
        }
        if compact {
            if resp.long_touched() { egui::Tooltip::for_widget(&resp).show(|ui| { ui.label(label); }); }
            return resp.on_hover_text(label);
        }
        p.text(egui::pos2(r.center().x, r.max.y - 7.0), egui::Align2::CENTER_CENTER, label, font, col);
        resp
    }

    /// Hover tooltip explaining why a ribbon button is currently disabled.
    /// Only truly unimplemented actions say "not in rustudio yet"; implemented
    /// buttons explain the actual reason (selection, Play mode, viewport focus,
    /// or plugin availability).
    pub(crate) fn disabled_ribbon_tooltip(&self, action: &str, label: &str) -> String {
        use rustudio_core::rustudio_settings::BuiltinTool;
        let playing = self.game.is_playing();
        match action {
            "union" => {
                if playing {
                    "Union: unavailable while playing".to_string()
                } else {
                    "Union: select 2 or more parts to combine".to_string()
                }
            }
            "intersect" => {
                if playing {
                    "Intersect: unavailable while playing".to_string()
                } else {
                    "Intersect: select 2 or more parts to intersect".to_string()
                }
            }
            "negate" => {
                if playing {
                    "Negate: unavailable while playing".to_string()
                } else {
                    "Negate: select 1 or more parts to negate".to_string()
                }
            }
            "separate" => {
                if playing {
                    "Separate: unavailable while playing".to_string()
                } else {
                    "Separate: select a Union, Intersection, or NegativePart to separate".to_string()
                }
            }
            "anchor" => "Anchor: select parts first".to_string(),
            "attachment" => {
                if self.builtin_tools.plugins_enabled
                    && self
                        .builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place"))
                        .is_some()
                {
                    if playing {
                        "Attachment: unavailable while playing".to_string()
                    } else if self.viewport_hidden() {
                        "Attachment: switch to the 3D Viewport to use".to_string()
                    } else {
                        "Attachment: unavailable right now".to_string()
                    }
                } else {
                    "Attachment: select parts first".to_string()
                }
            }
            "weld" => {
                if playing {
                    "Weld: unavailable while playing".to_string()
                } else if self.viewport_hidden() {
                    "Weld: switch to the 3D Viewport to use".to_string()
                } else {
                    "Weld: unavailable right now".to_string()
                }
            }
            "constraint" => {
                if playing {
                    "Constraint: unavailable while playing".to_string()
                } else if self.builtin_tools.plugins_enabled {
                    "Constraint: Roblox's ConstraintTool plugin is unavailable".to_string()
                } else {
                    "Constraint: unavailable right now".to_string()
                }
            }
            "material" => {
                if self.builtin_tools.use_roblox(BuiltinTool::MaterialPicker) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else if !self.native_tool_loaded(crate::plugin_host::builtin_suite::MATERIAL_PICKER_ID) {
                    format!("{label}: disabled in Manage Plugins")
                } else {
                    "Material: select parts first".to_string()
                }
            }
            "color" | "effect" => format!("{label}: select parts first"),
            "tool_select" | "tool_move" | "tool_scale" | "tool_rotate" => {
                if self.builtin_tools.use_roblox(BuiltinTool::Draggers) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else if !self.native_tool_loaded(crate::plugin_host::builtin_suite::DRAGGERS_ID) {
                    format!("{label}: disabled in Manage Plugins")
                } else {
                    format!("{label}: unavailable right now")
                }
            }
            "toolbox" => {
                if self.builtin_tools.use_roblox(BuiltinTool::Toolbox) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else {
                    format!("{label}: disabled in Manage Plugins")
                }
            }
            "terrain_editor" => {
                if self.builtin_tools.use_roblox(BuiltinTool::TerrainEditor) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else {
                    format!("{label}: disabled in Manage Plugins")
                }
            }
            "character" => {
                if self.builtin_tools.use_roblox(BuiltinTool::RigBuilder) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else {
                    format!("{label}: disabled in Manage Plugins")
                }
            }
            "asset_manager" | "command_bar" | "bee_animate" => format!("{label}: disabled in Manage Plugins"),
            "clip_editor" => {
                if self.builtin_tools.use_roblox(BuiltinTool::AnimationEditor) {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else if let Some(b) = self.bundled_capability_button(action) {
                    if self.viewport_hidden() && !b.clickable_when_viewport_hidden {
                        format!("{label}: switch to the 3D Viewport to use")
                    } else {
                        format!("{label}: unavailable right now")
                    }
                } else {
                    format!("{label}: disabled in Manage Plugins")
                }
            }
            "avatar_setup" => {
                if self.builtin_tools.plugins_enabled {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else {
                    format!("{label}: enable Roblox built-in plugins in Settings")
                }
            }
            "pivot" | "pivot_reset" | "align" | "style_editor" | "nine_slice_editor" | "path_editor"
            | "texture_viewer" | "find_in_place" | "tag_editor" | "audio_discovery" | "material_manager"
            | "collision_groups" | "wind_direction" | "localization_tools" | "object_browser"
            | "player_emulator" | "event_emulator" | "force_visualization" => {
                if let Some(b) = self.bundled_capability_button(action) {
                    if self.viewport_hidden() && !b.clickable_when_viewport_hidden {
                        format!("{label}: switch to the 3D Viewport to use")
                    } else if matches!(action, "pivot" | "pivot_reset") {
                        format!("{label}: select a Part or Model first")
                    } else if !b.tooltip.is_empty() {
                        format!("{label}: {}", b.tooltip)
                    } else {
                        format!("{label}: unavailable right now")
                    }
                } else if self.builtin_tools.plugins_enabled {
                    format!("{label}: Roblox's built-in plugin is unavailable")
                } else {
                    format!("{label}: plugin is not loaded (check Manage Plugins)")
                }
            }
            "import_model" | "import_3d" | "gui" | "script" | "transform" | "part"
            | "panel_explorer" | "panel_properties" | "panel_output" | "panel_bytecode"
            | "experience_settings" | "avatar_settings" | "constraint_details"
            | "show_welds" | "draw_constraints_on_top" => {
                if playing {
                    format!("{label}: unavailable while playing")
                } else {
                    format!("{label}: unavailable right now")
                }
            }
            _ => format!("{label}: not in rustudio yet"),
        }
    }

    /// A ribbon button for an action; disabled ones say so. Returns its rect.
    pub(crate) fn rb(&mut self, ui: &mut egui::Ui, icon: &str, label: &str, action: &str, active: bool, act: &mut Option<String>) -> Rect {
        let (enabled, _) = self.action_state(action);
        let plugin_icon = self.action_plugin_icon(action);
        let resp = self.rb_icon(ui, icon, Some(action), plugin_icon.as_deref(), label, active, enabled);
        let rect = resp.rect;
        if enabled {
            if resp.clicked() {
                *act = Some(action.to_string());
            }
            if let Some(desc) = match action {
                "union" => Some(("Combine selected parts into a single UnionOperation", "Ctrl+Shift+G")),
                "intersect" => Some(("Keep only the overlapping volume of selected parts", "Ctrl+Shift+I")),
                "negate" => Some(("Negate selected parts into cutters (or un-negate)", "Ctrl+Shift+N")),
                "separate" => Some(("Split selected unions or negative parts back into source parts", "Ctrl+Shift+U")),
                "weld" => Some(("Weld selected parts, or click two parts in the viewport to join them with a WeldConstraint", "")),
                _ => None,
            } {
                let sc = if desc.1.is_empty() {
                    String::new()
                } else {
                    self.ui.shortcuts.menu_display_shortcut(action, desc.1)
                };
                let tip = if sc.is_empty() {
                    format!("{label}: {}", desc.0)
                } else {
                    format!("{label} ({sc}): {}", desc.0)
                };
                resp.on_hover_text(tip);
            }
        } else {
            let tip = self.disabled_ribbon_tooltip(action, label);
            resp.on_hover_text(tip);
        }
        rect
    }

    /// Home > Import: native Import Roblox Model when built-in plugins are OFF;
    /// split button for Studio's 3D Asset Importer + Import Roblox Model when ON.
    fn import_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        if !self.builtin_tools.plugins_enabled || !self.action_state("import_3d").0 {
            self.rb(ui, "file-import", "Import", "import_model", false, act);
            return;
        }
        let active = self.action_state("import_3d").1 == Some(true);
        let icon_uri = self.action_plugin_icon("import_3d");
        let resp = self.rb_icon_dropdown(ui, "file-import", Some("import_3d"), icon_uri.as_deref(), "Import", active, true);
        self.ui_rects.insert("home.import", resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        let ar = ui.interact(arrow.expand2(Vec2::new(3.0, 5.0)), egui::Id::new("import_arrow"), Sense::click());
        let arrow_col = if ar.hovered() { theme::text() } else { theme::text_dim() };
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", arrow_col);
        if resp.clicked() && !ar.hovered() {
            *act = Some("import_3d".into());
        }
        egui::Popup::menu(&ar).show(|ui| {
            if ui.button("Import 3D… (Ctrl+M)").clicked() {
                *act = Some("import_3d".into());
                ui.close();
            }
            if ui.button("Import Roblox Model…").clicked() {
                *act = Some("import_model".into());
                ui.close();
            }
        });
    }

    /// Model > Attachment: native Attachment inserter when built-in plugins are
    /// OFF; Studio's ConstraintTool Attachment / Bone placer when ON.
    fn attachment_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        if !self.builtin_tools.plugins_enabled
            || self.builtin_plugin_button("ConstraintTool", Some("Attachment"), Some("Place")).is_none()
        {
            self.rb(ui, "circle-dot", "Attachment", "attachment", false, act);
            return;
        }
        let (enabled, active) = self.action_state("attachment");
        let bone_active = self.action_state("constraint:Bone").1 == Some(true);
        let active = active == Some(true) || bone_active;
        let icon_uri = if bone_active {
            self.builtin_plugin_button("ConstraintTool", Some("Bone"), Some("Place"))
                .map(|b| b.icon.clone())
        } else {
            self.action_plugin_icon("attachment")
        };
        let resp = self.rb_icon_dropdown(ui, "circle-dot", Some("attachment"), icon_uri.as_deref(), "Attachment", active, enabled);
        self.ui_rects.insert("model.attachment", resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        let ar = ui.interact(arrow.expand2(Vec2::new(3.0, 5.0)), egui::Id::new("attachment_arrow"), Sense::click());
        let arrow_col = if ar.hovered() { theme::text() } else { theme::text_dim() };
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", arrow_col);
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some("attachment".into());
        }
        if !enabled {
            resp.on_hover_text(self.disabled_ribbon_tooltip("attachment", "Attachment"));
        }
        let ctx = ui.ctx().clone();
        egui::Popup::menu(&ar).show(|ui| {
            for &(tb, label) in crate::plugin_host::builtin_lazy::ATTACHMENT_MENU_ITEMS {
                let icon = self
                    .builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))
                    .map(|b| b.icon.clone())
                    .unwrap_or_default();
                let item_on = self.action_state(&format!("constraint:{tb}")).1 == Some(true);
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    let p = ui.painter().clone();
                    if !self.paint_builtin_icon(&ctx, &p, ir, &icon, Color32::WHITE) {
                        rustudio_engine::ti::paint(&p, ir, "circle-dot", ribbon_icon_color("circle-dot"));
                    }
                    if ui.selectable_label(item_on, label).clicked() {
                        *act = Some(format!("constraint:{tb}"));
                        ui.close();
                    }
                });
            }
        });
    }

    /// Model > Constraint: Studio's ConstraintTool dropdown. Without Roblox's
    /// built-in plugins it lists the same classes natively (one insertion
    /// between the selected parts); with them, their own Studio PNG icons.
    fn constraint_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let (enabled, active) = self.action_state("constraint");
        if !self.has_roblox_constraint_tool() {
            let resp = self.rb_icon_dropdown(ui, "link", Some("constraint"), None, "Constraint", active == Some(true), enabled);
            self.ui_rects.insert("model.constraint", resp.rect);
            let arrow = ribbon_dropdown_arrow_rect(resp.rect);
            rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::text_dim());
            if !enabled {
                resp.on_hover_text(self.disabled_ribbon_tooltip("constraint", "Constraint"));
                return;
            }
            egui::Popup::menu(&resp)
                .id(egui::Id::new(CONSTRAINT_MENU_ID))
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    egui::Grid::new("constraint_menu_grid")
                        .num_columns(4)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            let rows = CONSTRAINT_MENU_LEFT.len().max(CONSTRAINT_MENU_RIGHT.len());
                            for row in 0..rows {
                                constraint_menu_entry(ui, CONSTRAINT_MENU_LEFT.get(row).copied(), act);
                                constraint_menu_entry(ui, CONSTRAINT_MENU_RIGHT.get(row).copied(), act);
                                ui.end_row();
                            }
                        });
                });
            return;
        }
        if !enabled {
            let r = self.rb(ui, "link", "Constraint", "constraint", false, act);
            self.ui_rects.insert("model.constraint", r);
            return;
        }
        let active_icon = crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS
            .iter()
            .flatten()
            .find_map(|(tb, _)| {
                let b = self.builtin_plugin_button("ConstraintTool", Some(tb), Some("Place"))?;
                b.active.then(|| b.icon.clone())
            })
            .or_else(|| {
                self.builtin_plugin_button("ConstraintTool", Some("HingeConstraint"), Some("Place"))
                    .map(|b| b.icon.clone())
            });
        let resp = self.rb_icon_dropdown(ui, "link", Some("constraint"), active_icon.as_deref(), "Constraint", active == Some(true), true);
        self.ui_rects.insert("model.constraint", resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::text_dim());
        let ctx = ui.ctx().clone();
        egui::Popup::menu(&resp)
            .id(egui::Id::new(CONSTRAINT_MENU_ID))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(168.0);
                for entry in crate::plugin_host::builtin_lazy::CONSTRAINT_MENU_ITEMS {
                    let Some((tb, label)) = *entry else {
                        ui.separator();
                        continue;
                    };
                    let Some(btn) = self.builtin_plugin_button("ConstraintTool", Some(tb), Some("Place")).cloned() else {
                        continue;
                    };
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                        let p = ui.painter().clone();
                        if !self.paint_builtin_icon(&ctx, &p, ir, &btn.icon, Color32::WHITE) {
                            rustudio_engine::ti::paint(&p, ir, "link", ribbon_icon_color("link"));
                        }
                        if ui.selectable_label(btn.active, label).clicked() {
                            *act = Some(format!("constraint:{tb}"));
                            ui.close();
                        }
                    });
                }
            });
    }

    fn rb_class(&mut self, ui: &mut egui::Ui, icon: &str, label: &str, action: &str, class: &str, act: &mut Option<String>) {
        let (enabled, _) = self.action_state(action);
        let resp = ribbon_button_for(ui, icon, Some(action), label, false, enabled);
        if enabled {
            if resp.clicked() {
                *act = Some(format!("class:{class}"));
            }
        } else {
            resp.on_hover_text(format!("Select a GUI object to add a {class} to it"));
        }
    }

    /// A ribbon button whose drop-down inserts one of `classes` into the selection.
    fn class_menu_button(&mut self, ui: &mut egui::Ui, icon: &str, label: &str, action: &str, classes: &[&str], act: &mut Option<String>) {
        let (enabled, _) = self.action_state(action);
        let resp = ribbon_button_for(ui, icon, Some(action), label, false, enabled);
        if !enabled {
            resp.on_hover_text(format!("{label}: select where it goes first"));
            return;
        }
        egui::Popup::menu(&resp).show(|ui| {
            for c in classes {
                ui.horizontal(|ui| {
                    crate::icons::class_icon(ui, c, 16.0);
                    if ui.selectable_label(false, *c).clicked() {
                        *act = Some(format!("class:{c}"));
                        ui.close();
                    }
                });
            }
        });
    }

    /// Home / Model > Group: split button whose primary face dynamically
    /// switches between **Ungroup** (when a single Model or Folder is selected)
    /// and **Group** (otherwise). The dropdown always offers Group as Model,
    /// Group as Folder, and Ungroup.
    fn group_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let ungroup_primary = self.selection_should_ungroup();
        let (primary_action, primary_icon, primary_label) = if ungroup_primary {
            ("ungroup", "folder-minus", "Ungroup")
        } else {
            ("group", "box-multiple", "Group")
        };
        let (enabled, _) = self.action_state(primary_action);
        let resp = self.rb_icon_dropdown(
            ui,
            primary_icon,
            Some(primary_action),
            None,
            primary_label,
            false,
            enabled,
        );
        let rect_key = if self.ui.tab == RibbonTab::Home {
            "home.group"
        } else {
            "model.group"
        };
        self.ui_rects.insert(rect_key, resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        let ar = ui.interact(
            arrow.expand2(Vec2::new(3.0, 5.0)),
            egui::Id::new(("group_arrow", self.ui.tab)),
            Sense::click(),
        );
        let arrow_col = if ar.hovered() { theme::text() } else { theme::text_dim() };
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", arrow_col);
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some(primary_action.into());
        }
        let tip = if ungroup_primary {
            let sc = self.ui.shortcuts.menu_display_shortcut("ungroup", "Ctrl+U");
            if sc.is_empty() {
                "Ungroup: ungroup the selected Model or Folder".to_string()
            } else {
                format!("Ungroup ({sc}): ungroup the selected Model or Folder")
            }
        } else if !enabled {
            "Group: select objects to group".to_string()
        } else {
            let sc = self.ui.shortcuts.menu_display_shortcut("group", "Ctrl+G");
            if sc.is_empty() {
                "Group: group selected objects into a Model".to_string()
            } else {
                format!("Group ({sc}): group selected objects into a Model")
            }
        };
        resp.on_hover_text(tip);

        let group_enabled = self.action_state("group").0;
        let group_folder_enabled = self.action_state("group_folder").0;
        let ungroup_enabled = self.action_state("ungroup").0;
        egui::Popup::menu(&ar).show(|ui| {
            ui.set_min_width(164.0);
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    ir,
                    "box-multiple",
                    if group_enabled { theme::text() } else { theme::text_dim() },
                );
                if ui
                    .add_enabled(group_enabled, egui::Button::selectable(false, "Group as Model"))
                    .clicked()
                {
                    *act = Some("group".into());
                    ui.close();
                }
            });
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    ir,
                    "folder-plus",
                    if group_folder_enabled { theme::text() } else { theme::text_dim() },
                );
                if ui
                    .add_enabled(group_folder_enabled, egui::Button::selectable(false, "Group as Folder"))
                    .clicked()
                {
                    *act = Some("group_folder".into());
                    ui.close();
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    ir,
                    "folder-minus",
                    if ungroup_enabled { theme::text() } else { theme::text_dim() },
                );
                if ui
                    .add_enabled(ungroup_enabled, egui::Button::selectable(false, "Ungroup"))
                    .clicked()
                {
                    *act = Some("ungroup".into());
                    ui.close();
                }
            });
        });
    }

    /// Home / Model > Lock: split button matching Roblox Studio. Clicking the
    /// button toggles the Lock Tool (click parts in the viewport to lock or
    /// unlock them); the dropdown offers Lock Tool, Lock/Unlock Selection, and
    /// Unlock All.
    fn lock_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let (enabled, active) = self.action_state("lock_tool");
        let active = active == Some(true);
        let resp = self.rb_icon_dropdown(ui, "lock", Some("lock_tool"), None, "Lock", active, enabled);
        let rect_key = if self.ui.tab == RibbonTab::Home { "home.lock" } else { "model.lock" };
        self.ui_rects.insert(rect_key, resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        let ar = ui.interact(arrow.expand2(Vec2::new(3.0, 5.0)), egui::Id::new(("lock_arrow", self.ui.tab)), Sense::click());
        let arrow_col = if ar.hovered() { theme::text() } else { theme::text_dim() };
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", arrow_col);
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some("lock_tool".into());
        }
        let sc = self.ui.shortcuts.menu_display_shortcut("lock_tool", "Alt+L");
        let tip = if !enabled {
            "Lock Tool: unavailable while playing".to_string()
        } else if sc.is_empty() {
            "Lock Tool: click parts in the viewport to lock or unlock them".to_string()
        } else {
            format!("Lock Tool ({sc}): click parts in the viewport to lock or unlock them")
        };
        resp.on_hover_text(tip);
        let (sel_lock_enabled, sel_lock_checked) = self.action_state("lock");
        let sel_lock_label = if sel_lock_checked == Some(true) {
            "Unlock Selection"
        } else {
            "Lock Selection"
        };
        egui::Popup::menu(&ar).show(|ui| {
            ui.set_min_width(156.0);
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), ir, "lock", if enabled { theme::text() } else { theme::text_dim() });
                if ui.add_enabled(enabled, egui::Button::selectable(active, "Lock Tool")).clicked() {
                    *act = Some("lock_tool".into());
                    ui.close();
                }
            });
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(
                    ui.painter(),
                    ir,
                    if sel_lock_checked == Some(true) { "lock-open" } else { "lock" },
                    if sel_lock_enabled { theme::text() } else { theme::text_dim() },
                );
                if ui
                    .add_enabled(sel_lock_enabled, egui::Button::selectable(sel_lock_checked == Some(true), sel_lock_label))
                    .clicked()
                {
                    *act = Some("lock".into());
                    ui.close();
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), ir, "lock-open", theme::text());
                if ui.selectable_label(false, "Unlock All").clicked() {
                    *act = Some("unlock_all".into());
                    ui.close();
                }
            });
        });
    }

    /// Part: inserts a block; the arrow beside it lists the shapes (Studio).
    fn part_button(&mut self, ui: &mut egui::Ui, act: &mut Option<String>) {
        let enabled = self.action_state("part").0;
        let resp = ribbon_button_dropdown_for(ui, "cube", Some("part"), "Part", false, enabled);
        self.ui_rects.insert("insert.part", resp.rect);
        self.hud.toolbar_buttons += 1;
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        let ar = ui.interact(arrow.expand2(Vec2::new(3.0, 5.0)), egui::Id::new("part_arrow"), Sense::click());
        let arrow_col = if ar.hovered() { theme::text() } else { theme::text_dim() };
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", arrow_col);
        if enabled && resp.clicked() && !ar.hovered() {
            *act = Some("part".into());
        }
        egui::Popup::menu(&ar).show(|ui| {
            for (label, a) in [
                ("Block", "part_block"),
                ("Sphere", "part_sphere"),
                ("Wedge", "part_wedge"),
                ("Corner Wedge", "part_corner"),
                ("Cylinder", "part_cylinder"),
            ] {
                if ui.button(label).clicked() {
                    *act = Some(a.into());
                    ui.close();
                }
            }
        });
    }

    /// The dragger settings drop-down, labelled with the movement mode
    /// (Studio's "Geometric ▾"): Dragger modes Geometric | Physical
    /// (DraggerService.DraggerMovementMode), Collisions (plugin.CollisionEnabled),
    /// Join Surfaces (plugin:GetJoinMode()), then Snap: Use Bounding Boxes
    /// (DraggerService.UseBoundingBoxes) and Snap to Parts (PartSnapEnabled).
    fn movement_mode_button(&mut self, ui: &mut egui::Ui) {
        let mode = if self.physical_drag { "Physical" } else { "Geometric" };
        let studio_act = if self.physical_drag { "physical" } else { "geometric" };
        let resp = ribbon_button_dropdown_for(ui, if self.physical_drag { "atom-2" } else { "geometry" }, Some(studio_act), mode, false, true);
        self.ui_rects.insert("model.geometric", resp.rect);
        let arrow = ribbon_dropdown_arrow_rect(resp.rect);
        rustudio_engine::ti::paint(ui.painter(), arrow, "chevron-down", theme::text_dim());
        let resp = resp.on_hover_text("Dragger settings: movement mode, collisions, joins and snapping");
        egui::Popup::menu(&resp)
            .id(egui::Id::new(DRAGGER_MENU_ID))
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.dragger_menu(ui));
    }

    fn dragger_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_width(186.0);
        ui.spacing_mut().item_spacing.y = 6.0;
        let head = |ui: &mut egui::Ui, t: &str| {
            ui.label(egui::RichText::new(t).size(12.5).color(theme::text()));
        };
        ui.add_space(2.0);
        head(ui, "Dragger modes");
        // Segmented Geometric | Physical toggle.
        let (r, _) = ui.allocate_exact_size(Vec2::new(186.0, 26.0), Sense::hover());
        ui.painter().rect_filled(r, 4.0, theme::panel_dark());
        ui.painter().rect_stroke(r, 4.0, egui::Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
        for (i, (label, physical)) in [("Geometric", false), ("Physical", true)].into_iter().enumerate() {
            let half = Rect::from_min_size(r.min + Vec2::new(i as f32 * r.width() / 2.0, 0.0), Vec2::new(r.width() / 2.0, r.height()));
            let resp = ui.interact(half, egui::Id::new(("dragger_mode", i)), Sense::click());
            self.ui_rects.insert(if physical { "dragger.physical" } else { "dragger.geometric" }, half);
            let on = self.physical_drag == physical;
            if on {
                ui.painter().rect_filled(half.shrink(2.0), 3.0, if theme::is_dark() { theme::active_tab() } else { theme::select_bg() });
            } else if resp.hovered() {
                ui.painter().rect_filled(half.shrink(2.0), 3.0, theme::hover_bg());
            }
            let fg = if on && theme::is_dark() { theme::selection_text() } else { theme::text() };
            ui.painter().text(half.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), fg);
            if resp.clicked() {
                self.physical_drag = physical;
            }
        }
        ui.add_space(2.0);
        let r = ui.checkbox(&mut self.collisions, "Collisions")
            .on_hover_text("Physical drags and handle moves / scales stop where parts would overlap");
        self.ui_rects.insert("dragger.collisions", r.rect);
        let r = ui.checkbox(&mut self.join_surfaces, "Join Surfaces")
            .on_hover_text("Dropped parts are welded to the parts they touch");
        self.ui_rects.insert("dragger.join", r.rect);
        ui.add_space(2.0);
        head(ui, "Snap");
        let r = ui.checkbox(&mut self.use_bounding_boxes, "Use Bounding Boxes")
            .on_hover_text("Drop onto the bounding box of the part under the mouse instead of its shape");
        self.ui_rects.insert("dragger.bbox", r.rect);
        let r = ui.checkbox(&mut self.part_snap, "Snap to Parts")
            .on_hover_text("Snap the dragged selection's edges and centre to the target's (Shift+C)");
        self.ui_rects.insert("dragger.part_snap", r.rect);
        ui.add_space(2.0);
        head(ui, "Gizmo");
        ui.checkbox(&mut self.game.local_space, "Local Space (Ctrl+L)")
            .on_hover_text("Align Move, Scale, and Rotate gizmo handles to the selection's local axes");
        let mut bbox_handles = crate::studio_settings::flag("Studio", "Use Bounding Box Move Handles", false);
        if ui
            .checkbox(&mut bbox_handles, "Bounding Box Move Handles")
            .on_hover_text("Place Move arrows outside the selection's bounding box instead of at its center")
            .changed()
        {
            crate::studio_settings::set(
                "Studio",
                "Use Bounding Box Move Handles",
                crate::studio_settings::Val::Bool(bbox_handles),
            );
        }
        let mut show_meas = crate::studio_settings::flag("Studio", "DraggerShowMeasurement", true);
        if ui
            .checkbox(&mut show_meas, "Numeric Measurements")
            .on_hover_text("Show live distance, angle, and GUI size/position readouts while dragging gizmos")
            .changed()
        {
            crate::studio_settings::set(
                "Studio",
                "DraggerShowMeasurement",
                crate::studio_settings::Val::Bool(show_meas),
            );
        }
        ui.add_space(2.0);
    }

    /// Studio's snap controls: a check box and an increment for moves, then
    /// for rotations. Studio turns a snap on when its increment is changed to
    /// more than zero.
    fn snap_widget(&mut self, ui: &mut egui::Ui) {
        ui.vertical(|ui| {
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.game.snap_move, "").on_hover_text("Snap moves to the grid");
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), r, "arrows-move", theme::text_dim());
                let dv = egui::DragValue::new(&mut self.game.move_inc)
                    .range(0.01..=512.0)
                    .speed(0.1)
                    .max_decimals(4)
                    .suffix(" studs");
                let resp = ui.add(dv);
                if resp.changed() && self.game.move_inc > 0.0 {
                    // Quantize drag-scrubbed increments so pointer-delta f32 noise
                    // (e.g. 0.30000001, 1.14732) doesn't poison every subsequent snap.
                    if resp.dragged() {
                        self.game.move_inc = ((self.game.move_inc as f64 * 100.0).round() / 100.0).clamp(0.01, 512.0) as f32;
                    }
                    self.game.snap_move = true;
                }
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.game.snap_rotate, "").on_hover_text("Snap rotation");
                let (r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                rustudio_engine::ti::paint(ui.painter(), r, "rotate", theme::text_dim());
                let dv = egui::DragValue::new(&mut self.game.rotate_inc)
                    .range(0.1..=180.0)
                    .speed(0.5)
                    .max_decimals(3)
                    .suffix("°");
                let resp = ui.add(dv);
                if resp.changed() && self.game.rotate_inc > 0.0 {
                    if resp.dragged() {
                        self.game.rotate_inc = ((self.game.rotate_inc as f64 * 10.0).round() / 10.0).clamp(0.1, 180.0) as f32;
                    }
                    self.game.snap_rotate = true;
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    /// Every icon the top row and the ribbon name exists in the bundled set.
    #[test]
    fn icons_exist() {
        let all = include_str!("studio_ribbon.rs");
        // (the code above this test module, not the test's own strings)
        let src = &all[..all.find("#[cfg(test)]").unwrap_or(all.len())];
        let quoted: Vec<&str> = src.split('"').collect();
        let mut missing = Vec::new();
        for w in quoted.windows(2) {
            let calls = ["rb(ui, ", "top_icon(ui, ", "class_menu_button(ui, ", "rb_class(ui, ", "ribbon_button(ui, "];
            if calls.iter().any(|p| w[0].ends_with(p)) && !rustudio_engine::ti::has(w[1]) {
                missing.push(w[1]);
            }
        }
        for i in [
            "pointer",
            "arrows-move",
            "resize",
            "rotate-clockwise-2",
            "user",
            "user-plus",
            "chevron-left",
            "chevron-right",
            "chevron-down",
            "box-multiple",
            "folder-plus",
            "folder-minus",
            "folder-code",
            "plug-connected",
            "sparkles",
            "rotate",
            "dots-vertical",
            "check",
        ] {
            if !rustudio_engine::ti::has(i) {
                missing.push(i);
            }
        }
        assert!(missing.is_empty(), "icons not in Tabler: {missing:?}");
    }

    #[test]
    fn studio_top_row_never_overlaps_across_widths() {
        use crate::studio_ui::{tab_rect_key, RibbonTab};

        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;

        let left_keys = [
            "test.type",
            "test.play",
            "test.pause",
            "test.stop",
            "test.device_simulator",
            "test.fly_pad",
        ];
        let right_keys = ["assistant.button", "filesync.button", "mcp.button", "account"];

        for width in [1440.0_f32, 1220.0, 1140.0, 980.0, 761.0, 560.0] {
            ed.ui_rects.clear();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::top("testbar")
                    .frame(
                        egui::Frame::new()
                            .fill(rustudio_engine::theme::panel())
                            .inner_margin(egui::Margin::symmetric(8, 4)),
                    )
                    .show(ui, |ui| {
                        ed.studio_top_row(ui);
                    });
            });
            out.textures_delta.clear();

            let tab_rects: Vec<_> = RibbonTab::ALL
                .into_iter()
                .map(|t| (t, *ed.ui_rects.get(tab_rect_key(t)).expect("tab rect recorded")))
                .collect();
            let left_rects: Vec<_> = left_keys
                .iter()
                .filter_map(|k| ed.ui_rects.get(*k).copied().map(|r| (*k, r)))
                .collect();
            let right_rects: Vec<_> = right_keys
                .iter()
                .filter_map(|k| ed.ui_rects.get(*k).copied().map(|r| (*k, r)))
                .collect();
            let overflow_r = ed.ui_rects.get("ribbon.overflow").copied();

            for (t, tr) in &tab_rects {
                if tr.width() <= 0.0 || tr.height() <= 0.0 {
                    continue;
                }
                for (lk, lr) in &left_rects {
                    assert!(
                        !tr.intersects(*lr),
                        "width={width}: tab {t:?} ({tr:?}) overlapped left control {lk} ({lr:?})"
                    );
                }
                for (rk, rr) in &right_rects {
                    assert!(
                        !tr.intersects(*rr),
                        "width={width}: tab {t:?} ({tr:?}) overlapped right control {rk} ({rr:?})"
                    );
                }
                if let Some(ov) = overflow_r {
                    assert!(
                        tr.max.x <= ov.min.x + 0.5,
                        "width={width}: tab {t:?} ({tr:?}) overlapped overflow menu ({ov:?})"
                    );
                }
            }

            if let Some(ov) = overflow_r {
                for (lk, lr) in &left_rects {
                    assert!(
                        !ov.intersects(*lr),
                        "width={width}: overflow menu ({ov:?}) overlapped left control {lk} ({lr:?})"
                    );
                }
                for (rk, rr) in &right_rects {
                    assert!(
                        !ov.intersects(*rr),
                        "width={width}: overflow menu ({ov:?}) overlapped right control {rk} ({rr:?})"
                    );
                }
            }

            // Visible adjacent tabs must not overlap each other and must stay on the same single row.
            let play_r = ed.ui_rects["test.play"];
            let visible_tabs: Vec<_> = tab_rects
                .iter()
                .filter(|(_, r)| r.width() > 0.0 && r.height() > 0.0)
                .collect();
            for (t, tr) in &visible_tabs {
                assert!(
                    (tr.min.y - play_r.min.y).abs() < 4.0,
                    "width={width}: tab {t:?} must stay on the single mezzanine row"
                );
            }
            for pair in visible_tabs.windows(2) {
                assert!(
                    pair[0].1.max.x <= pair[1].1.min.x + 0.5,
                    "width={width}: tabs {:?} and {:?} overlap: {:?} vs {:?}",
                    pair[0].0,
                    pair[1].0,
                    pair[0].1,
                    pair[1].1
                );
            }

            if width >= 1400.0 {
                assert!(overflow_r.is_none(), "wide window ({width}) should show + not overflow menu");
            } else if width <= 960.0 {
                assert!(overflow_r.is_some(), "narrow window ({width}) should turn + into overflow menu");
            }
            if overflow_r.is_some() {
                let asst_w = ed.ui_rects["assistant.button"].width();
                let mcp_w = ed.ui_rects["mcp.button"].width();
                let collab_w = ed.ui_rects["collab.button"].width();
                assert!(
                    asst_w <= 30.0 && mcp_w <= 30.0 && collab_w <= 30.0,
                    "width={width}: Assistant ({asst_w}), MCP ({mcp_w}), and Collaborate ({collab_w}) must compact before middle tabs overflow"
                );
            }
        }
    }

    #[test]
    fn studio_ribbon_drag_scroll_and_overflow_chevrons() {
        use crate::app::Tool;
        use super::RibbonScrollState;

        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        let scroll_id = egui::Id::new("studio_ribbon_scroll_state");

        let mut time = 0.0_f64;
        let mut run_frame = |ed: &mut crate::app::Editor, width: f32, events: Vec<egui::Event>| {
            time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.0),
                )),
                time: Some(time),
                predicted_dt: 0.016,
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                egui::Panel::top("toolbar")
                    .frame(
                        egui::Frame::new()
                            .fill(rustudio_engine::theme::panel())
                            .inner_margin(egui::Margin::symmetric(6, 4)),
                    )
                    .show(ui, |ui| {
                        ed.studio_ribbon(ui);
                    });
            });
            out.textures_delta.clear();
        };

        // 1. Wide desktop: all Home ribbon buttons fit, so no overflow chevrons appear.
        run_frame(ed, 1600.0, vec![]);
        run_frame(ed, 1600.0, vec![]);
        assert!(ed.ui_rects.get("ribbon.scroll_left").is_none());
        assert!(ed.ui_rects.get("ribbon.scroll_right").is_none());

        // 2. iPad width (1024px): Home tab overflows on the right -> right chevron appears.
        run_frame(ed, 1024.0, vec![]);
        run_frame(ed, 1024.0, vec![]);
        assert!(ed.ui_rects.get("ribbon.scroll_left").is_none());
        assert!(ed.ui_rects.get("ribbon.scroll_right").is_some());

        // 3. Short tap on a visible button clicks normally without scrolling.
        ed.tool = Tool::Select;
        let scale_tap = ed.ui_rects["tool.scale"].center();
        run_frame(
            ed,
            1024.0,
            vec![
                egui::Event::PointerMoved(scale_tap),
                egui::Event::PointerButton {
                    pos: scale_tap,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ed,
            1024.0,
            vec![egui::Event::PointerButton {
                pos: scale_tap,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(ed.tool, Tool::Scale, "tapping a ribbon button should activate it");
        let after_tap = ctx.data_mut(|d| d.get_temp::<RibbonScrollState>(scroll_id).unwrap_or_default()).scroll_x;
        assert!(after_tap < 0.5, "tapping a ribbon button must not move scroll ({after_tap})");

        // 4. Horizontal drag starting over the Move button scrolls the ribbon WITHOUT activating Move.
        let start = ed.ui_rects["tool.move"].center();
        run_frame(
            ed,
            1024.0,
            vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton {
                    pos: start,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        for step in 1..=6 {
            let p = egui::pos2(start.x - step as f32 * 20.0, start.y);
            run_frame(ed, 1024.0, vec![egui::Event::PointerMoved(p)]);
        }
        let end = egui::pos2(start.x - 120.0, start.y);
        run_frame(
            ed,
            1024.0,
            vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let state: RibbonScrollState = ctx.data_mut(|d| d.get_temp(scroll_id).unwrap_or_default());
        assert!(
            state.scroll_x > 80.0,
            "horizontal drag should scroll ribbon right, got scroll_x={}",
            state.scroll_x
        );
        assert_eq!(ed.tool, Tool::Scale, "dragging over Move button must not click it");
        assert!(ed.ui_rects.get("ribbon.scroll_left").is_some(), "scrolled ribbon should show left chevron");

        // 5. After fling settles, tapping a button that scrolled into the visible area works without scrolling.
        for _ in 0..45 {
            run_frame(ed, 1024.0, vec![]);
        }
        let part_rect = ed.ui_rects["insert.part"];
        assert!(
            part_rect.center().x > 40.0 && part_rect.center().x < 980.0,
            "Part button should be clearly visible after scrolling ({part_rect:?})"
        );
        let tap = part_rect.center();
        let before_part_tap = ctx.data_mut(|d| d.get_temp::<RibbonScrollState>(scroll_id).unwrap_or_default()).scroll_x;
        let rev_before = ed.game.doc.revision;
        run_frame(
            ed,
            1024.0,
            vec![
                egui::Event::PointerMoved(tap),
                egui::Event::PointerButton {
                    pos: tap,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ed,
            1024.0,
            vec![egui::Event::PointerButton {
                pos: tap,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(ed.game.doc.revision > rev_before, "tapping Part after scrolling should insert a part");
        let after_part_tap = ctx.data_mut(|d| d.get_temp::<RibbonScrollState>(scroll_id).unwrap_or_default()).scroll_x;
        assert!(
            (after_part_tap - before_part_tap).abs() < 0.5,
            "tapping a visible button after scrolling must not shift scroll ({before_part_tap} -> {after_part_tap})"
        );

        // 6. Clicking the left overflow chevron smoothly scrolls back toward 0.
        let left_btn = ed.ui_rects["ribbon.scroll_left"].center();
        run_frame(
            ed,
            1024.0,
            vec![
                egui::Event::PointerMoved(left_btn),
                egui::Event::PointerButton {
                    pos: left_btn,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        run_frame(
            ed,
            1024.0,
            vec![egui::Event::PointerButton {
                pos: left_btn,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for _ in 0..30 {
            run_frame(ed, 1024.0, vec![]);
        }
        let scrolled_back = ctx.data_mut(|d| d.get_temp::<RibbonScrollState>(scroll_id).unwrap_or_default()).scroll_x;
        assert!(
            scrolled_back < 1.0,
            "clicking left overflow chevron should animate scroll back to start, got {scrolled_back}"
        );
    }

    #[test]
    fn disabled_ribbon_tooltips_never_mislabel_implemented_actions() {
        let ctx = egui::Context::default();
        rustudio_engine::theme::apply(&ctx);
        let mut app = crate::app::RustudioApp::new_in(
            &ctx,
            None,
            None,
            None,
            crate::app::Harness::test_empty(),
            false,
        );
        let ed = &mut app.ed;
        ed.builtin_tools.plugins_enabled = false;

        let implemented = [
            ("anchor", "Anchor"),
            ("attachment", "Attachment"),
            ("weld", "Weld"),
            ("constraint", "Constraint"),
            ("union", "Union"),
            ("intersect", "Intersect"),
            ("negate", "Negate"),
            ("separate", "Separate"),
            ("material", "Material"),
            ("color", "Color"),
            ("effect", "Effect"),
            ("pivot", "Pivot"),
            ("pivot_reset", "Reset"),
            ("align", "Align"),
            ("toolbox", "Toolbox"),
            ("terrain_editor", "Terrain"),
            ("asset_manager", "Assets"),
            ("character", "Character"),
            ("bee_animate", "Clip Editor+"),
            ("clip_editor", "Legacy Clip Editor"),
            ("command_bar", "Command"),
            ("style_editor", "Style Editor"),
            ("nine_slice_editor", "9-Slice"),
            ("path_editor", "Path2D"),
            ("texture_viewer", "Textures"),
            ("find_in_place", "Find"),
            ("tool_select", "Select"),
            ("tool_move", "Move"),
            ("tool_scale", "Scale"),
            ("tool_rotate", "Rotate"),
            ("avatar_setup", "Setup"),
        ];
        for (action, label) in implemented {
            let tip = ed.disabled_ribbon_tooltip(action, label);
            assert!(
                !tip.contains("not in rustudio yet"),
                "implemented action {action:?} must not say 'not in rustudio yet', got: {tip:?}"
            );
        }

        // Genuinely unimplemented buttons still report "not in rustudio yet".
        for (action, label) in [
            ("texture_tool", "Texture"),
            ("accessory_editor", "Accessory"),
            ("graph_editor", "Graph Editor"),
            ("breakpoints", "Breakpoints"),
        ] {
            let tip = ed.disabled_ribbon_tooltip(action, label);
            assert!(
                tip.contains("not in rustudio yet"),
                "unimplemented action {action:?} should say 'not in rustudio yet', got: {tip:?}"
            );
        }
    }
}
