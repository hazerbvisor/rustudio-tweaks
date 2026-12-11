//! Mobile-first Start Page UI for portrait phones, landscape phones, and narrow
//! screens/tablets. Keeps the desktop Start Page in `start_page.rs` untouched.

use std::path::PathBuf;

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, Vec2,
};
use rustudio_account::cloud::GroupInfo;
use rustudio_account::{parse_place_ref, Experience, ExperienceSource};
use rustudio_engine::{theme, ti};

use crate::app::Editor;

use super::template_prefs::Entry;
use super::templates::Kind;
use super::{ago, creator, dashed_rect, elide, signed_out, unix_now, Do, Listing, MobileTab};

// ── Theme-adaptive mobile surface helpers ────────────────────────────────────

fn bar_bg() -> Color32 {
    if theme::is_dark() {
        theme::panel_dark()
    } else {
        theme::panel()
    }
}

fn card_bg() -> Color32 {
    if theme::is_dark() {
        theme::panel_dark()
    } else {
        theme::panel()
    }
}

fn card_hover_bg() -> Color32 {
    if theme::is_dark() {
        theme::active_tab()
    } else {
        theme::faint_bg()
    }
}

fn card_border() -> Color32 {
    theme::divider().gamma_multiply(if theme::is_dark() { 0.72 } else { 0.85 })
}

fn input_bg() -> Color32 {
    if theme::is_dark() {
        theme::bg()
    } else {
        theme::panel_alt()
    }
}

fn secondary_btn_bg() -> Color32 {
    if theme::is_dark() {
        theme::panel_alt()
    } else {
        theme::panel()
    }
}

fn chip_bg() -> Color32 {
    if theme::is_dark() {
        theme::panel_dark()
    } else {
        theme::panel()
    }
}

fn accent_tint_bg() -> Color32 {
    theme::accent().gamma_multiply(if theme::is_dark() { 0.22 } else { 0.12 })
}

fn accent_fg() -> Color32 {
    theme::text_on(theme::accent())
}

fn clamp_i8(v: f32) -> i8 {
    v.clamp(0.0, 120.0).round() as i8
}

// ── Responsive mobile card metrics ───────────────────────────────────────────

#[derive(Clone, Copy)]
struct MobileCardSize {
    w: f32,
    h: f32,
    thumb_h: f32,
    gap: f32,
    radius: u8,
    title_pt: f32,
    sub_pt: f32,
}

fn mobile_grid_metrics(avail_w: f32, compact: bool) -> (usize, MobileCardSize) {
    let avail = avail_w.max(200.0);
    let gap = if compact { 10.0 } else { 12.0 };
    let cols = if avail < 260.0 {
        1
    } else if avail < 520.0 {
        2
    } else if avail < 660.0 {
        3
    } else if avail < 920.0 {
        4
    } else {
        5
    };
    let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor().max(130.0);
    // 1:1 square artwork (full card width × full card width) so Roblox square
    // icons/thumbnails display completely edge-to-edge with zero crop or pillars.
    let thumb_h = w;
    let footer_h = if compact { 52.0 } else { 54.0 };
    let cs = MobileCardSize {
        w,
        h: thumb_h + footer_h,
        thumb_h,
        gap,
        radius: 12,
        title_pt: if compact { 14.0 } else { 14.5 },
        sub_pt: if compact { 11.5 } else { 12.0 },
    };
    (cols, cs)
}

fn mobile_grid(
    ui: &mut egui::Ui,
    compact: bool,
    n: usize,
    mut each: impl FnMut(&mut egui::Ui, usize, MobileCardSize),
) {
    let (cols, cs) = mobile_grid_metrics(ui.available_width(), compact);
    let mut i = 0;
    while i < n {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = cs.gap;
            for _ in 0..cols {
                if i >= n {
                    break;
                }
                each(ui, i, cs);
                i += 1;
            }
        });
        ui.add_space(cs.gap);
    }
}

/// Computes `object-fit: cover` UV coordinates for a texture of `tex_size`
/// rendered inside `rect`, cropping evenly without distortion or letterboxing.
fn cover_uv(tex_size: Vec2, rect: Rect) -> Rect {
    let tw = tex_size.x.max(1.0);
    let th = tex_size.y.max(1.0);
    let rw = rect.width().max(1.0);
    let rh = rect.height().max(1.0);
    let tex_aspect = tw / th;
    let rect_aspect = rw / rh;
    if rect_aspect > tex_aspect {
        let v_span = (tex_aspect / rect_aspect).clamp(0.05, 1.0);
        // Slightly bias upward (0.44) so character/scene focal points stay centered.
        let v_top = (1.0 - v_span) * 0.44;
        Rect::from_min_max(Pos2::new(0.0, v_top), Pos2::new(1.0, (v_top + v_span).min(1.0)))
    } else {
        let u_span = (rect_aspect / tex_aspect).clamp(0.05, 1.0);
        let u_left = (1.0 - u_span) * 0.5;
        Rect::from_min_max(Pos2::new(u_left, 0.0), Pos2::new((u_left + u_span).min(1.0), 1.0))
    }
}

/// Paints a full-bleed cover-cropped thumbnail with rounded top corners, or a
/// full-bleed tinted fallback tile with bold initials while loading.
fn paint_full_bleed_thumb(
    p: &egui::Painter,
    r: Rect,
    radius: u8,
    tex: Option<(egui::TextureId, Vec2)>,
    name: &str,
) {
    let top_cr = CornerRadius { nw: radius, ne: radius, sw: 0, se: 0 };
    if let Some((tex_id, tex_size)) = tex {
        let uv = cover_uv(tex_size, r);
        p.add(egui::epaint::RectShape::filled(r, top_cr, Color32::WHITE).with_texture(tex_id, uv));
    } else {
        let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        let hue = (h % 360) as f32 / 360.0;
        let base: Color32 = egui::ecolor::Hsva::new(
            hue,
            if theme::is_dark() { 0.44 } else { 0.48 },
            if theme::is_dark() { 0.42 } else { 0.62 },
            1.0,
        )
        .into();
        p.rect_filled(r, top_cr, base);
        let top_half = Rect::from_min_max(r.min, Pos2::new(r.max.x, r.center().y));
        p.rect_filled(top_half, top_cr, Color32::from_white_alpha(20));
        let initials: String = name
            .split_whitespace()
            .filter_map(|w| w.chars().next())
            .take(2)
            .flat_map(|c| c.to_uppercase())
            .collect();
        let label = if initials.is_empty() { "?".to_string() } else { initials };
        p.text(
            r.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional((r.height() * 0.30).clamp(24.0, 38.0)),
            Color32::WHITE,
        );
    }
    // Crisp hairline separating bright artwork from card footer (important in Light theme).
    p.line_segment(
        [Pos2::new(r.min.x, r.max.y), Pos2::new(r.max.x, r.max.y)],
        Stroke::new(1.0, theme::divider().gamma_multiply(if theme::is_dark() { 0.45 } else { 0.65 })),
    );
}

/// Paints a sleek pill badge overlaid in the top-left of card artwork.
fn paint_artwork_badge(p: &egui::Painter, thumb: Rect, label: &str, dot_color: Color32) {
    let font = FontId::proportional(10.5);
    let text_w = p.layout_no_wrap(label.to_string(), font.clone(), Color32::WHITE).size().x;
    let w = (text_w + 22.0).min(thumb.width() - 16.0);
    let b = Rect::from_min_size(thumb.min + Vec2::new(8.0, 8.0), Vec2::new(w, 20.0));
    p.rect_filled(b, CornerRadius::same(10), Color32::from_black_alpha(185));
    p.rect_stroke(b, CornerRadius::same(10), Stroke::new(0.75, Color32::from_white_alpha(45)), StrokeKind::Inside);
    p.circle_filled(Pos2::new(b.min.x + 8.5, b.center().y), 3.0, dot_color);
    let shown = elide(p, label, &font, (w - 18.0).max(16.0));
    p.text(
        Pos2::new(b.min.x + 15.0, b.center().y),
        Align2::LEFT_CENTER,
        shown,
        font,
        Color32::WHITE,
    );
}

fn paint_mobile_card(
    ui: &egui::Ui,
    r: Rect,
    cs: MobileCardSize,
    active: bool,
    title: &str,
    sub: &str,
    thumb: impl FnOnce(&egui::Painter, Rect),
) {
    let p = ui.painter().with_clip_rect(r.expand(1.0));
    let cr = CornerRadius::same(cs.radius);
    p.rect_filled(r, cr, if active { card_hover_bg() } else { card_bg() });
    let tr = Rect::from_min_size(r.min, Vec2::new(r.width(), cs.thumb_h));
    thumb(&p.with_clip_rect(tr), tr);
    let stroke = if active {
        Stroke::new(1.5, theme::select())
    } else {
        Stroke::new(1.0, card_border())
    };
    p.rect_stroke(r, cr, stroke, StrokeKind::Inside);

    let pad_x = 10.0;
    let max_text_w = (r.width() - pad_x * 2.0).max(40.0);
    let title_font = FontId::proportional(cs.title_pt);
    let title_str = elide(&p, title, &title_font, max_text_w);
    p.text(
        Pos2::new(r.min.x + pad_x, tr.max.y + 18.0),
        Align2::LEFT_CENTER,
        title_str,
        title_font,
        theme::text(),
    );
    let sub_font = FontId::proportional(cs.sub_pt);
    let sub_str = elide(&p, sub, &sub_font, max_text_w);
    p.text(
        Pos2::new(r.min.x + pad_x, tr.max.y + 38.0),
        Align2::LEFT_CENTER,
        sub_str,
        sub_font,
        theme::text_dim(),
    );
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

fn mobile_card(
    ui: &mut egui::Ui,
    cs: MobileCardSize,
    title: &str,
    sub: &str,
    thumb: impl FnOnce(&egui::Painter, Rect),
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(cs.w, cs.h), Sense::click());
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    paint_mobile_card(ui, r, cs, active, title, sub, thumb);
    resp
}

fn mobile_add_card(ui: &mut egui::Ui, cs: MobileCardSize) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(cs.w, cs.h), Sense::click());
    let p = ui.painter().with_clip_rect(r.expand(2.0));
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    let cr = CornerRadius::same(cs.radius);
    p.rect_filled(r, cr, if active { card_hover_bg() } else { card_bg().gamma_multiply(0.75) });
    dashed_rect(&p, r.shrink(1.5), if active { theme::select() } else { theme::divider() });

    let tr = Rect::from_min_size(r.min, Vec2::new(r.width(), cs.thumb_h));
    let center = tr.center();
    p.circle_filled(center, 22.0, if active { theme::accent() } else { accent_tint_bg() });
    let icon_col = if active { accent_fg() } else { theme::accent() };
    ti::paint(&p, Rect::from_center_size(center, Vec2::splat(20.0)), "plus", icon_col);

    let pad_x = 10.0;
    let max_text_w = (r.width() - pad_x * 2.0).max(40.0);
    let title_font = FontId::proportional(cs.title_pt);
    let title = elide(&p, "Add template", &title_font, max_text_w);
    p.text(
        Pos2::new(r.min.x + pad_x, tr.max.y + 18.0),
        Align2::LEFT_CENTER,
        title,
        title_font,
        theme::text(),
    );
    let sub_font = FontId::proportional(cs.sub_pt);
    let sub = elide(&p, "From a place file…", &sub_font, max_text_w);
    p.text(
        Pos2::new(r.min.x + pad_x, tr.max.y + 38.0),
        Align2::LEFT_CENTER,
        sub,
        sub_font,
        theme::text_dim(),
    );
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

// ── Reusable mobile controls ─────────────────────────────────────────────────

/// Draws a tactile icon + label button with guaranteed height and clean focus/press state.
fn action_button(
    ui: &mut egui::Ui,
    size: Vec2,
    icon: &str,
    label: &str,
    primary: bool,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    let cr = CornerRadius::same(11);
    let (bg, fg, icon_col, stroke) = if primary {
        let fill = if resp.is_pointer_button_down_on() {
            theme::accent().gamma_multiply(0.88)
        } else {
            theme::accent()
        };
        (fill, accent_fg(), accent_fg(), Stroke::NONE)
    } else {
        let fill = if active { card_hover_bg() } else { secondary_btn_bg() };
        let border = if active { theme::select() } else { theme::divider() };
        (fill, theme::text(), theme::text_dim(), Stroke::new(1.0, border))
    };
    p.rect_filled(r, cr, bg);
    if stroke != Stroke::NONE {
        p.rect_stroke(r, cr, stroke, StrokeKind::Inside);
    }
    let font = FontId::proportional(if primary { 14.0 } else { 13.5 });
    let icon_sz = 16.0;
    let gap = 6.0;
    let max_text_w = (r.width() - icon_sz - gap - 18.0).max(20.0);
    let shown = elide(p, label, &font, max_text_w);
    let text_w = p.layout_no_wrap(shown.clone(), font.clone(), fg).size().x;
    let total_w = icon_sz + gap + text_w;
    let start_x = r.center().x - total_w * 0.5;
    let icon_rect = Rect::from_center_size(Pos2::new(start_x + icon_sz * 0.5, r.center().y), Vec2::splat(icon_sz));
    ti::paint(p, icon_rect, icon, icon_col);
    p.text(
        Pos2::new(start_x + icon_sz + gap, r.center().y),
        Align2::LEFT_CENTER,
        shown,
        font,
        fg,
    );
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Draws a capsule filter pill (`34dp` tall).
fn filter_pill(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let font = FontId::proportional(13.0);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), theme::text()).size().x;
    let w = (text_w + 26.0).max(52.0);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
    let p = ui.painter();
    let cr = CornerRadius::same(17);
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    if selected {
        p.rect_filled(r, cr, theme::accent());
        p.text(r.center(), Align2::CENTER_CENTER, label, font, accent_fg());
    } else {
        p.rect_filled(r, cr, if active { card_hover_bg() } else { chip_bg() });
        p.rect_stroke(
            r,
            cr,
            Stroke::new(1.0, if active { theme::select() } else { card_border() }),
            StrokeKind::Inside,
        );
        p.text(r.center(), Align2::CENTER_CENTER, label, font, theme::text());
    }
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Inline subtle footer spinner while the next remote page is fetching.
fn mobile_loading_footer(ui: &mut egui::Ui, label: &str) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let font = FontId::proportional(13.0);
        let tw = ui.painter().layout_no_wrap(label.to_string(), font, theme::text_dim()).size().x;
        let total = 16.0 + 8.0 + tw;
        let pad = ((ui.available_width() - total) * 0.5).max(0.0);
        ui.add_space(pad);
        ui.add(egui::Spinner::new().size(15.0));
        ui.add_space(2.0);
        ui.label(RichText::new(label).size(13.0).color(theme::text_dim()));
    });
    ui.add_space(8.0);
}

/// True when `rect` is visible inside `clip` or within `buffer` vertical points of it.
fn rect_near_viewport(rect: Rect, clip: Rect, buffer: f32) -> bool {
    rect.max.y >= clip.min.y - buffer && rect.min.y <= clip.max.y + buffer
}

/// Clean section heading row with optional pill count badge.
fn section_heading(ui: &mut egui::Ui, title: &str, count: Option<String>, group_icon: Option<u64>) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if let Some(gid) = group_icon {
            let (ir, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
            crate::group_icons::paint(ui, ir, gid);
        }
        ui.label(RichText::new(title).size(16.0).strong().color(theme::text()));
        if let Some(n) = count {
            let font = FontId::proportional(11.5);
            let tw = ui.painter().layout_no_wrap(n.clone(), font.clone(), theme::text_dim()).size().x;
            let (br, _) = ui.allocate_exact_size(Vec2::new((tw + 14.0).max(24.0), 20.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(br, CornerRadius::same(10), if theme::is_dark() { theme::panel_alt() } else { theme::panel_dark() });
            p.text(br.center(), Align2::CENTER_CENTER, n, font, theme::text_dim());
        }
    });
    ui.add_space(10.0);
}

/// Clean mobile empty / sign-in state card.
fn empty_state_card(
    ui: &mut egui::Ui,
    icon: &str,
    title: &str,
    body: &str,
    actions: impl FnOnce(&mut egui::Ui),
) {
    ui.add_space(6.0);
    let max_w = ui.available_width().min(460.0);
    let side = ((ui.available_width() - max_w) * 0.5).max(0.0);
    ui.horizontal(|ui| {
        if side > 0.0 {
            ui.add_space(side);
        }
        Frame::new()
            .fill(card_bg())
            .stroke(Stroke::new(1.0, card_border()))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(20, 26))
            .show(ui, |ui| {
                ui.set_width((max_w - 40.0).max(180.0));
                ui.vertical_centered(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
                    ui.painter().circle_filled(ir.center(), 26.0, accent_tint_bg());
                    ti::paint(ui.painter(), Rect::from_center_size(ir.center(), Vec2::splat(24.0)), icon, theme::accent());
                    ui.add_space(12.0);
                    ui.label(RichText::new(title).size(16.0).strong().color(theme::text()));
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(RichText::new(body).size(13.5).color(theme::text_dim()))
                            .wrap(),
                    );
                    ui.add_space(16.0);
                    actions(ui);
                });
            });
    });
    ui.add_space(12.0);
}

/// Paints a soft horizontal right-edge fade when a scrollable strip overflows.
fn paint_right_fade(p: &egui::Painter, rect: Rect, bg: Color32) {
    let fade_w = 26.0f32.min(rect.width() * 0.25);
    let steps = 6;
    let step_w = fade_w / steps as f32;
    let [r, g, b, _] = bg.to_array();
    for i in 0..steps {
        let t = (i + 1) as f32 / steps as f32;
        let a = (t * t * 245.0).round() as u8;
        let x0 = rect.max.x - fade_w + i as f32 * step_w;
        let band = Rect::from_min_max(Pos2::new(x0, rect.min.y), Pos2::new(x0 + step_w + 0.5, rect.max.y));
        p.rect_filled(band, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(r, g, b, a));
    }
}

// ── Editor mobile Start Page implementation ──────────────────────────────────

impl Editor {
    /// Entry point for the mobile-first Start Page (portrait phone, landscape
    /// phone, narrow tablet, and narrow windows).
    pub(super) fn start_mobile_ui(
        &mut self,
        ui: &mut egui::Ui,
        screen: Rect,
        insets: [f32; 4],
        ime_h: f32,
        todo: &mut Vec<Do>,
    ) {
        let portrait = screen.width() < 680.0;
        let compact = screen.width() < 390.0;
        let side_pad = if compact { 12.0 } else { 14.0 };
        let top_inset = insets[1].clamp(0.0, 120.0);
        let left_inset = insets[0].clamp(0.0, 120.0);
        let right_inset = insets[2].clamp(0.0, 120.0);
        let bottom_inset = insets[3].clamp(0.0, 120.0);

        let visible_groups = self.mobile_visible_groups();
        let has_groups = !visible_groups.is_empty();

        if portrait {
            // ── Portrait Top Chrome: Brand + Refresh + Account, Search Pill, Section Tabs ──
            egui::Panel::top("start_mobile_top")
                .frame(
                    Frame::new()
                        .fill(bar_bg())
                        .inner_margin(Margin {
                            left: clamp_i8(left_inset.max(side_pad)),
                            right: clamp_i8(right_inset.max(side_pad)),
                            top: clamp_i8(top_inset + 10.0),
                            bottom: 0,
                        }),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.mobile_header_row(ui, compact, None, todo);
                    ui.add_space(10.0);
                    self.mobile_search_bar(ui, ui.available_width(), 40.0);
                    ui.add_space(6.0);
                    self.mobile_section_tabs(ui, compact, has_groups);
                });

            // ── Portrait Bottom Dock: Clean Place ID / Roblox URL Bar ──
            let bottom_pad = if ime_h > 0.0 {
                bottom_inset + ime_h + 8.0
            } else {
                bottom_inset.max(10.0)
            };
            egui::Panel::bottom("start_mobile_url")
                .frame(
                    Frame::new()
                        .fill(bar_bg())
                        .inner_margin(Margin {
                            left: clamp_i8(left_inset.max(side_pad)),
                            right: clamp_i8(right_inset.max(side_pad)),
                            top: 10,
                            bottom: clamp_i8(bottom_pad),
                        }),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.mobile_url_bar(ui, todo);
                });
        } else {
            // ── Landscape / Tablet Single-Row Top Bar ──
            let compact_h = screen.height() < 520.0;
            let rail_w = 198.0 + left_inset;
            let top_left_pad = left_inset.max(16.0);
            let brand_slot_w = (rail_w + 16.0 - top_left_pad).max(140.0);
            egui::Panel::top("start_mobile_top")
                .frame(
                    Frame::new()
                        .fill(bar_bg())
                        .inner_margin(Margin {
                            left: clamp_i8(top_left_pad),
                            right: clamp_i8(right_inset.max(16.0)),
                            top: clamp_i8(top_inset + 8.0),
                            bottom: 8,
                        }),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.mobile_header_row(ui, false, Some(brand_slot_w), todo);
                });

            // ── Landscape / Tablet Left Navigation Rail ──
            egui::Panel::left("start_mobile_rail")
                .exact_size(rail_w)
                .resizable(false)
                .frame(
                    Frame::new()
                        .fill(bar_bg())
                        .inner_margin(Margin {
                            left: clamp_i8(left_inset.max(12.0)),
                            right: 12,
                            top: if compact_h { 10 } else { 12 },
                            bottom: clamp_i8(bottom_inset.max(if compact_h { 10.0 } else { 12.0 })),
                        }),
                )
                .show_separator_line(true)
                .show(ui, |ui| {
                    self.mobile_landscape_rail(ui, compact_h, &visible_groups, todo);
                });
        }

        // ── Main Scrollable Content Area ──
        let body_left = if portrait { left_inset.max(side_pad) } else { 16.0 };
        let body_right = right_inset.max(if portrait { side_pad } else { 16.0 });
        let body_bottom = if portrait { 0.0 } else { bottom_inset.max(8.0) };
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(theme::bg())
                    .inner_margin(Margin {
                        left: clamp_i8(body_left),
                        right: clamp_i8(body_right),
                        top: 12,
                        bottom: clamp_i8(body_bottom),
                    }),
            )
            .show(ui, |ui| {
                ui.style_mut().spacing.scroll = egui::style::ScrollStyle::floating();
                self.mobile_error_banner(ui);
                egui::ScrollArea::vertical()
                    .id_salt("start_mobile_scroll")
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let searching = !self.start.search.trim().is_empty();
                        if searching {
                            self.mobile_search_results(ui, compact, &visible_groups, todo);
                        } else {
                            match self.start.mobile_tab {
                                MobileTab::Recent => {
                                    if portrait {
                                        self.mobile_quick_actions(ui, compact, todo);
                                        ui.add_space(12.0);
                                    }
                                    self.mobile_recent_view(ui, compact, todo);
                                }
                                MobileTab::Templates => {
                                    if portrait {
                                        self.mobile_quick_actions(ui, compact, todo);
                                        ui.add_space(12.0);
                                    }
                                    self.mobile_templates_view(ui, compact, todo);
                                }
                                MobileTab::Mine => self.mobile_experience_view(
                                    ui,
                                    compact,
                                    "mine",
                                    "My Experiences",
                                    ExperienceSource::Mine,
                                    "world",
                                    "No experiences yet",
                                    "Experiences owned by your Roblox account will appear here.",
                                    todo,
                                ),
                                MobileTab::Shared => self.mobile_experience_view(
                                    ui,
                                    compact,
                                    "shared",
                                    "Shared with Me",
                                    ExperienceSource::Shared,
                                    "share",
                                    "Nothing shared with you",
                                    "Team Create experiences shared with your account will appear here.",
                                    todo,
                                ),
                                MobileTab::Files => self.mobile_files_view(ui, portrait, todo),
                                MobileTab::Groups => self.mobile_groups_view(ui, compact, &visible_groups, todo),
                            }
                        }
                        ui.add_space(20.0);
                    });
            });

        if !portrait && self.start.mobile_url_sheet {
            self.mobile_url_modal(ui.ctx(), todo);
        }
    }

    fn mobile_visible_groups(&self) -> Vec<GroupInfo> {
        let Some(Ok(groups)) = &self.start.groups else {
            return Vec::new();
        };
        groups
            .iter()
            .filter(|g| {
                let l = self
                    .start
                    .lists
                    .get(&ExperienceSource::Group(g.id))
                    .and_then(|p| p.list.as_ref());
                !matches!(l, Some(Ok(v)) if v.is_empty()) && !matches!(l, Some(Err(_)))
            })
            .cloned()
            .collect()
    }

    /// Row 1 of mobile header: brand mark + optional inline search (landscape,
    /// aligned cleanly to the content column) + circular refresh button + crisp
    /// account avatar pill.
    fn mobile_header_row(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        landscape_brand_w: Option<f32>,
        todo: &mut Vec<Do>,
    ) {
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 38.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if let Some(brand_w) = landscape_brand_w {
                    ui.allocate_ui_with_layout(
                        Vec2::new(brand_w, 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(brand_w);
                            crate::icons::logo(ui, 26.0);
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("rustudio")
                                    .size(17.5)
                                    .strong()
                                    .color(theme::text()),
                            );
                        },
                    );
                } else {
                    crate::icons::logo(ui, if compact { 24.0 } else { 26.0 });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("rustudio")
                            .size(if compact { 16.0 } else { 17.5 })
                            .strong()
                            .color(theme::text()),
                    );
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    // Account pill (clean display name + avatar headshot, or Sign in).
                    let acct_resp = self.mobile_account_pill(ui, compact);
                    self.ui_rects.insert("account", acct_resp.rect);
                    if acct_resp.clicked() {
                        todo.push(Do::Account);
                    }

                    // Circular Studio Settings button matching the Refresh button.
                    let (sr, sresp) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::click());
                    self.ui_rects.insert("settings", sr);
                    let set_open = self.ui.studio_settings.open;
                    let set_active = sresp.hovered() || sresp.is_pointer_button_down_on();
                    let sp = ui.painter();
                    sp.circle_filled(
                        sr.center(),
                        18.0,
                        if set_open {
                            theme::accent()
                        } else if set_active {
                            card_hover_bg()
                        } else {
                            secondary_btn_bg()
                        },
                    );
                    sp.circle_stroke(
                        sr.center(),
                        18.0,
                        Stroke::new(
                            1.0,
                            if set_open || set_active {
                                theme::select()
                            } else {
                                card_border()
                            },
                        ),
                    );
                    ti::paint(
                        sp,
                        Rect::from_center_size(sr.center(), Vec2::splat(17.0)),
                        "settings",
                        if set_open {
                            theme::text_on(theme::accent())
                        } else {
                            theme::text()
                        },
                    );
                    if set_active {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if sresp.on_hover_text("Studio Settings").clicked() {
                        crate::android_bridge::haptic(crate::android_bridge::HapticKind::Tick);
                        todo.push(Do::Settings);
                    }

                    // Circular Refresh button with integrated loading spinner.
                    let busy = self.start.busy() || self.cloud.busy();
                    let (rr, rresp) = ui.allocate_exact_size(
                        Vec2::splat(36.0),
                        if busy { Sense::hover() } else { Sense::click() },
                    );
                    let active = !busy && (rresp.hovered() || rresp.is_pointer_button_down_on());
                    let p = ui.painter();
                    p.circle_filled(rr.center(), 18.0, if active { card_hover_bg() } else { secondary_btn_bg() });
                    p.circle_stroke(
                        rr.center(),
                        18.0,
                        Stroke::new(1.0, if active { theme::select() } else { card_border() }),
                    );
                    if busy {
                        let spin_rect = Rect::from_center_size(rr.center(), Vec2::splat(16.0));
                        ui.put(spin_rect, egui::Spinner::new().size(15.0));
                    } else {
                        ti::paint(
                            p,
                            Rect::from_center_size(rr.center(), Vec2::splat(17.0)),
                            "refresh",
                            theme::text(),
                        );
                        if active {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if rresp.on_hover_text("Refresh experiences").clicked() {
                            todo.push(Do::Refresh);
                        }
                    }

                    if landscape_brand_w.is_some() {
                        ui.add_space(4.0);
                        let search_w = (ui.available_width() - 2.0).max(160.0);
                        self.mobile_search_bar(ui, search_w, 36.0);
                    }
                });
            },
        );
    }

    fn mobile_account_pill(&self, ui: &mut egui::Ui, compact: bool) -> egui::Response {
        let signed = self.game.account.signed_in();
        let checking = self.game.account.checking();
        let short_name = if signed {
            self.game
                .account
                .names()
                .map(|(_, disp)| disp)
                .unwrap_or_else(|| match &self.game.account.state {
                    crate::account_ui::SessionState::SignedIn(w) => {
                        w.split(" (").next().unwrap_or(w).to_string()
                    }
                    _ => "Account".to_string(),
                })
        } else if checking {
            "Checking…".to_string()
        } else {
            "Sign in".to_string()
        };

        let font = FontId::proportional(13.0);
        let max_label_w = if compact { 72.0 } else { 118.0 };
        let shown = elide(ui.painter(), &short_name, &font, max_label_w);
        let text_w = ui.painter().layout_no_wrap(shown.clone(), font.clone(), theme::text()).size().x;
        let has_avatar = signed && self.game.account.active_id().is_some();
        let lead_w = if has_avatar { 26.0 } else { 16.0 };
        let pill_w = (lead_w + 8.0 + text_w + 18.0).max(if signed { 84.0 } else { 88.0 });
        let (r, resp) = ui.allocate_exact_size(Vec2::new(pill_w, 36.0), Sense::click());
        let active = resp.hovered() || resp.is_pointer_button_down_on();
        let cr = CornerRadius::same(18);
        let p = ui.painter();

        if !signed && !checking {
            p.rect_filled(r, cr, if active { theme::accent().gamma_multiply(0.9) } else { accent_tint_bg() });
            p.rect_stroke(r, cr, Stroke::new(1.0, theme::accent().gamma_multiply(0.55)), StrokeKind::Inside);
        } else {
            p.rect_filled(r, cr, if active { card_hover_bg() } else { secondary_btn_bg() });
            p.rect_stroke(
                r,
                cr,
                Stroke::new(1.0, if active { theme::select() } else { card_border() }),
                StrokeKind::Inside,
            );
        }

        let mut x = r.min.x + if has_avatar { 5.0 } else { 11.0 };
        if let (true, Some(uid)) = (signed, self.game.account.active_id()) {
            let av_rect = Rect::from_min_size(Pos2::new(x, r.center().y - 13.0), Vec2::splat(26.0));
            let uname = self.game.account.profile().map(|pr| pr.name.as_str()).unwrap_or("");
            self.game.account.paint_head(ui, av_rect, uid, uname);
            x = av_rect.max.x + 8.0;
        } else {
            let icon_rect = Rect::from_center_size(Pos2::new(x + 7.0, r.center().y), Vec2::splat(15.0));
            let col = if !signed && !checking {
                if active { accent_fg() } else { theme::accent() }
            } else {
                theme::text_dim()
            };
            ti::paint(ui.painter(), icon_rect, "user", col);
            x += 20.0;
        }
        let text_col = if !signed && !checking {
            if active { accent_fg() } else { theme::accent() }
        } else {
            theme::text()
        };
        ui.painter().text(
            Pos2::new(x, r.center().y),
            Align2::LEFT_CENTER,
            shown,
            font,
            text_col,
        );
        if active {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        resp.on_hover_text("Roblox account")
    }

    /// Rounded pill search input with leading Tabler search icon and trailing clear button.
    fn mobile_search_bar(&mut self, ui: &mut egui::Ui, width: f32, height: f32) {
        let search_id = ui.make_persistent_id("mobile_start_search_edit");
        let focused = ui.ctx().memory(|m| m.has_focus(search_id));
        let has_text = !self.start.search.is_empty();
        let cr = CornerRadius::same(11);
        let stroke = if focused {
            Stroke::new(1.5, theme::select())
        } else {
            Stroke::new(1.0, card_border())
        };
        Frame::new()
            .fill(input_bg())
            .stroke(stroke)
            .corner_radius(cr)
            .inner_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                let inner_w = (width - 20.0).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(inner_w, height),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        ti::paint(ui.painter(), ir, "search", theme::text_dim());
                        ui.add_space(4.0);
                        let clear_reserve = if has_text { 30.0 } else { 0.0 };
                        let edit_w = (ui.available_width() - clear_reserve).max(60.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.start.search)
                                .id(search_id)
                                .frame(Frame::NONE)
                                .font(FontId::proportional(14.0))
                                .hint_text(
                                    RichText::new("Search templates, places, files…")
                                        .color(theme::text_dim()),
                                )
                                .desired_width(edit_w),
                        );
                        if has_text {
                            let (xr, xresp) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
                            let p = ui.painter();
                            p.circle_filled(
                                xr.center(),
                                10.0,
                                if xresp.hovered() { card_hover_bg() } else { theme::panel_alt() },
                            );
                            ti::paint(
                                p,
                                Rect::from_center_size(xr.center(), Vec2::splat(12.0)),
                                "x",
                                theme::text(),
                            );
                            if xresp.clicked() {
                                self.start.search.clear();
                            }
                        }
                    },
                );
            });
    }

    /// Clean primary section tab bar (portrait) with accent underline active indicator
    /// and soft edge fade if overflowing on ultra-compact viewports.
    fn mobile_section_tabs(&mut self, ui: &mut egui::Ui, compact: bool, has_groups: bool) {
        let mut tabs: Vec<(MobileTab, &'static str)> = vec![
            (MobileTab::Recent, "Recent"),
            (MobileTab::Templates, "Templates"),
            (MobileTab::Mine, "Mine"),
            (MobileTab::Shared, "Shared"),
            (MobileTab::Files, "Files"),
        ];
        if has_groups || self.start.mobile_tab == MobileTab::Groups {
            tabs.push((MobileTab::Groups, "Groups"));
        }

        let avail = ui.available_width();
        let font = FontId::proportional(if compact { 12.5 } else { 13.5 });
        let pad_x = if compact { 6.5 } else { 9.0 };
        let gap = if compact { 1.0 } else { 2.0 };
        let widths: Vec<f32> = tabs
            .iter()
            .map(|(_, label)| {
                let tw = ui
                    .painter()
                    .layout_no_wrap((*label).to_string(), font.clone(), theme::text())
                    .size()
                    .x;
                (tw + pad_x * 2.0).ceil()
            })
            .collect();
        let total_w: f32 = widths.iter().sum::<f32>() + gap * (tabs.len().saturating_sub(1) as f32);
        let fits = total_w <= avail + 1.0;

        let out = egui::ScrollArea::horizontal()
            .id_salt("start_mobile_tabs")
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    // Distribute breathing room evenly when all tabs fit cleanly.
                    let extra = if fits && !tabs.is_empty() {
                        ((avail - total_w) / tabs.len() as f32).clamp(0.0, 14.0)
                    } else {
                        0.0
                    };
                    for ((tab, label), base_w) in tabs.iter().zip(widths.iter()) {
                        let selected = self.start.mobile_tab == *tab;
                        let w = base_w + extra;
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
                        let active = resp.hovered() || resp.is_pointer_button_down_on();
                        let p = ui.painter();
                        if active && !selected {
                            let hl = r.shrink2(Vec2::new(2.0, 5.0));
                            p.rect_filled(hl, CornerRadius::same(8), card_hover_bg().gamma_multiply(0.6));
                        }
                        let fg = if selected { theme::text() } else { theme::text_dim() };
                        let text_pos = Pos2::new(r.center().x, r.center().y - 1.0);
                        p.text(text_pos, Align2::CENTER_CENTER, *label, font.clone(), fg);
                        if selected {
                            p.text(
                                text_pos + Vec2::new(0.4, 0.0),
                                Align2::CENTER_CENTER,
                                *label,
                                font.clone(),
                                fg,
                            );
                            let bar_w = (r.width() - 10.0).max(20.0);
                            let bar = Rect::from_min_max(
                                Pos2::new(r.center().x - bar_w * 0.5, r.max.y - 3.0),
                                Pos2::new(r.center().x + bar_w * 0.5, r.max.y),
                            );
                            p.rect_filled(bar, CornerRadius::same(2), theme::accent());
                        }
                        if resp.clicked() {
                            self.start.mobile_tab = *tab;
                            if *tab != MobileTab::Groups {
                                self.start.mobile_group = None;
                            }
                        }
                        if active {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    }
                    if !fits {
                        ui.add_space(14.0);
                    }
                });
            });

        if !fits {
            let max_scroll = (out.content_size.x - out.inner_rect.width()).max(0.0);
            if out.state.offset.x + 4.0 < max_scroll {
                paint_right_fade(ui.painter(), out.inner_rect, bar_bg());
            }
        }
    }

    /// Portrait quick actions: prominent accent `+ New Place` primary CTA alongside
    /// compact outlined `File` & `Folder` secondary actions.
    fn mobile_quick_actions(&mut self, ui: &mut egui::Ui, compact: bool, todo: &mut Vec<Do>) {
        let gap = 8.0;
        let w = ui.available_width();
        let h = 44.0;
        #[cfg(not(target_arch = "wasm32"))]
        let show_folder = true;
        #[cfg(target_arch = "wasm32")]
        let show_folder = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            if show_folder {
                let primary_w = ((w - gap * 2.0) * 0.44).floor().max(122.0);
                let sec_w = ((w - gap * 2.0 - primary_w) * 0.5).floor().max(76.0);
                let new_label = if compact { "New Place" } else { "New Place" };
                if action_button(ui, Vec2::new(primary_w, h), "plus", new_label, true).clicked() {
                    todo.push(Do::Template(self.start.default_template()));
                }
                if action_button(ui, Vec2::new(sec_w, h), "file", "File", false).clicked() {
                    todo.push(Do::OpenFile(None));
                }
                if action_button(ui, Vec2::new(sec_w, h), "folder-open", "Folder", false).clicked() {
                    todo.push(Do::OpenFolder);
                }
            } else {
                let primary_w = ((w - gap) * 0.56).floor().max(140.0);
                let sec_w = (w - gap - primary_w).floor().max(100.0);
                if action_button(ui, Vec2::new(primary_w, h), "plus", "New Place", true).clicked() {
                    todo.push(Do::Template(self.start.default_template()));
                }
                if action_button(ui, Vec2::new(sec_w, h), "file", "Open File", false).clicked() {
                    todo.push(Do::OpenFile(None));
                }
            }
        });
    }

    /// Landscape & tablet left navigation rail: crisp actions, icon-labeled
    /// primary tabs, group shortcuts, and a compact Place ID / URL launcher.
    fn mobile_landscape_rail(
        &mut self,
        ui: &mut egui::Ui,
        compact_h: bool,
        visible_groups: &[GroupInfo],
        todo: &mut Vec<Do>,
    ) {
        let w = ui.available_width();
        let primary_h = if compact_h { 36.0 } else { 40.0 };
        let sec_h = if compact_h { 32.0 } else { 36.0 };
        let row_h = if compact_h { 32.0 } else { 36.0 };
        if action_button(ui, Vec2::new(w, primary_h), "plus", "New Place", true).clicked() {
            todo.push(Do::Template(self.start.default_template()));
        }
        ui.add_space(if compact_h { 6.0 } else { 8.0 });
        #[cfg(not(target_arch = "wasm32"))]
        {
            let half = ((w - 8.0) * 0.5).floor();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if action_button(ui, Vec2::new(half, sec_h), "file", "File", false).clicked() {
                    todo.push(Do::OpenFile(None));
                }
                if action_button(ui, Vec2::new(half, sec_h), "folder-open", "Folder", false).clicked() {
                    todo.push(Do::OpenFolder);
                }
            });
        }
        #[cfg(target_arch = "wasm32")]
        {
            if action_button(ui, Vec2::new(w, sec_h), "file", "Open File", false).clicked() {
                todo.push(Do::OpenFile(None));
            }
        }
        ui.add_space(if compact_h { 8.0 } else { 10.0 });

        // Pinned footer: Place ID / URL modal button.
        let footer_h = sec_h + 14.0;
        let nav_h = (ui.available_height() - footer_h).max(80.0);
        egui::ScrollArea::vertical()
            .id_salt("start_mobile_rail_scroll")
            .scroll_source(egui::scroll_area::ScrollSource::ALL)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .max_height(nav_h)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let items = [
                    (MobileTab::Recent, "clock", "Recent"),
                    (MobileTab::Templates, "layout-grid", "Templates"),
                    (MobileTab::Mine, "world", "My Experiences"),
                    (MobileTab::Shared, "share", "Shared"),
                    (MobileTab::Files, "folder", "Files"),
                ];
                for (tab, icon, label) in items {
                    let selected = self.start.mobile_tab == tab;
                    if rail_nav_row(ui, w, row_h, Some(icon), None, label, selected).clicked() {
                        self.start.mobile_tab = tab;
                        self.start.mobile_group = None;
                    }
                }
                if !visible_groups.is_empty() {
                    ui.add_space(4.0);
                    let all_sel = self.start.mobile_tab == MobileTab::Groups && self.start.mobile_group.is_none();
                    if rail_nav_row(ui, w, row_h, Some("users"), None, "Groups", all_sel).clicked() {
                        self.start.mobile_tab = MobileTab::Groups;
                        self.start.mobile_group = None;
                    }
                    for g in visible_groups {
                        let sel = self.start.mobile_tab == MobileTab::Groups
                            && self.start.mobile_group == Some(g.id);
                        if rail_nav_row(ui, w, row_h, None, Some(g.id), &g.name, sel).clicked() {
                            self.start.mobile_tab = MobileTab::Groups;
                            self.start.mobile_group = Some(g.id);
                        }
                    }
                }
            });

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if action_button(ui, Vec2::new(w, sec_h), "link", "Place ID / URL", false).clicked() {
                self.start.mobile_url_sheet = true;
            }
            ui.add_space(6.0);
            let (sep_r, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
            ui.painter().line_segment(
                [Pos2::new(sep_r.min.x, sep_r.center().y), Pos2::new(sep_r.max.x, sep_r.center().y)],
                Stroke::new(1.0, card_border()),
            );
        });
    }

    /// Docked portrait bottom Place ID / URL pill bar with leading link icon and accent Open CTA.
    fn mobile_url_bar(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Do>) {
        let edit_id = ui.make_persistent_id("mobile_start_url_edit");
        let focused = ui.ctx().memory(|m| m.has_focus(edit_id));
        let ready = !self.start.url.trim().is_empty();
        let cr = CornerRadius::same(12);
        let stroke = if focused {
            Stroke::new(1.5, theme::select())
        } else {
            Stroke::new(1.0, card_border())
        };
        let avail_w = ui.available_width();
        Frame::new()
            .fill(input_bg())
            .stroke(stroke)
            .corner_radius(cr)
            .inner_margin(Margin { left: 12, right: 5, top: 0, bottom: 0 })
            .show(ui, |ui| {
                let inner_w = (avail_w - 17.0).max(120.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(inner_w, 44.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        ti::paint(
                            ui.painter(),
                            ir,
                            "link",
                            if focused { theme::accent() } else { theme::text_dim() },
                        );
                        ui.add_space(4.0);
                        let btn_w = 68.0;
                        let edit_w = (ui.available_width() - btn_w - 8.0).max(80.0);
                        let r = ui.add(
                            egui::TextEdit::singleline(&mut self.start.url)
                                .id(edit_id)
                                .frame(Frame::NONE)
                                .font(FontId::proportional(14.0))
                                .hint_text(
                                    RichText::new("Open by Place ID or Roblox URL…")
                                        .color(theme::text_dim()),
                                )
                                .desired_width(edit_w),
                        );
                        ui.add_space(4.0);
                        let (br, bresp) = ui.allocate_exact_size(
                            Vec2::new(btn_w, 34.0),
                            if ready { Sense::click() } else { Sense::hover() },
                        );
                        let p = ui.painter();
                        let bcr = CornerRadius::same(9);
                        let (bg, fg) = if ready {
                            (
                                if bresp.is_pointer_button_down_on() {
                                    theme::accent().gamma_multiply(0.88)
                                } else {
                                    theme::accent()
                                },
                                accent_fg(),
                            )
                        } else {
                            (
                                if theme::is_dark() {
                                    theme::panel_alt()
                                } else {
                                    theme::divider().gamma_multiply(0.55)
                                },
                                theme::text_dim(),
                            )
                        };
                        p.rect_filled(br, bcr, bg);
                        if !ready {
                            p.rect_stroke(br, bcr, Stroke::new(1.0, card_border()), StrokeKind::Inside);
                        }
                        p.text(br.center(), Align2::CENTER_CENTER, "Open", FontId::proportional(13.5), fg);
                        if ready && bresp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        let go = (ready && bresp.clicked())
                            || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                        if go {
                            match parse_place_ref(&self.start.url) {
                                Ok(p) => todo.push(Do::Cloud(p.place_id, false)),
                                Err(e) => self.start.url_error = Some(e),
                            }
                        }
                    },
                );
            });
    }

    /// Landscape modal sheet for "Open by Place ID or Roblox URL".
    fn mobile_url_modal(&mut self, ctx: &egui::Context, todo: &mut Vec<Do>) {
        let modal_w = (ctx.content_rect().width() - 48.0).clamp(280.0, 440.0);
        let modal = egui::Modal::new(egui::Id::new("start_mobile_url_modal"))
            .frame(
                Frame::new()
                    .fill(card_bg())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(18.0),
            )
            .show(ctx, |ui| {
                ui.set_width(modal_w);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Open by Place ID or URL").size(16.0).strong().color(theme::text()));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (xr, xresp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                        ui.painter().circle_filled(
                            xr.center(),
                            14.0,
                            if xresp.hovered() { card_hover_bg() } else { secondary_btn_bg() },
                        );
                        ti::paint(
                            ui.painter(),
                            Rect::from_center_size(xr.center(), Vec2::splat(14.0)),
                            "x",
                            theme::text(),
                        );
                        if xresp.clicked() {
                            self.start.mobile_url_sheet = false;
                        }
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Paste a numeric place ID or a roblox.com/games/… link.")
                        .size(13.0)
                        .color(theme::text_dim()),
                );
                ui.add_space(12.0);
                let prev_len = todo.len();
                self.mobile_url_bar(ui, todo);
                if todo.len() > prev_len {
                    self.start.mobile_url_sheet = false;
                }
                if let Some(err) = &self.start.url_error {
                    ui.add_space(8.0);
                    ui.label(RichText::new(err).size(12.5).color(theme::warn()));
                }
            });
        if modal.should_close() {
            self.start.mobile_url_sheet = false;
        }
    }

    fn mobile_error_banner(&mut self, ui: &mut egui::Ui) {
        let Some(e) = self
            .cloud
            .open_error
            .clone()
            .or_else(|| self.start.open_error.clone())
            .or_else(|| self.start.url_error.clone())
        else {
            return;
        };
        Frame::new()
            .fill(theme::error().gamma_multiply(0.14))
            .stroke(Stroke::new(1.0, theme::error().gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Label::new(RichText::new(e).size(13.0).color(theme::error())).wrap());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (xr, xresp) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
                        ti::paint(
                            ui.painter(),
                            Rect::from_center_size(xr.center(), Vec2::splat(14.0)),
                            "x",
                            theme::error(),
                        );
                        if xresp.on_hover_text("Dismiss").clicked() {
                            self.cloud.open_error = None;
                            self.start.open_error = None;
                            self.start.url_error = None;
                        }
                    });
                });
            });
        ui.add_space(10.0);
    }

    // ── Templates tab ────────────────────────────────────────────────────────

    fn mobile_templates_view(&mut self, ui: &mut egui::Ui, compact: bool, todo: &mut Vec<Do>) {
        let signed_in = self.game.account.signed_in();
        let checking = self.game.account.checking();
        let tab = self.start.template_tab;
        let mine = self.start.tpl_mine;
        let entries = self.start.tpl.entries(&self.start.templates);
        let hidden_n = entries.iter().filter(|e| self.start.tpl.is_hidden(e)).count();
        let has_custom = !self.start.tpl.custom.is_empty();

        let mut available: Vec<Entry> = Vec::with_capacity(entries.len());
        let mut signed_out_hidden = 0usize;
        for e in entries {
            let ok = match &e {
                Entry::Roblox(t) => signed_in || self.start.template_available_signed_out(t.place_id),
                Entry::Custom(_) => true,
            };
            if ok {
                available.push(e);
            } else if !self.start.tpl.is_hidden(&e) {
                signed_out_hidden += 1;
            }
        }
        let has_kind = |k: Kind| {
            signed_in
                || available.iter().any(|e| {
                    matches!(e, Entry::Roblox(t) if t.kind == k) && !self.start.tpl.is_hidden(e)
                })
        };
        let (has_generic, has_gameplay, has_theme) = (
            has_kind(Kind::Generic),
            has_kind(Kind::Gameplay),
            has_kind(Kind::Theme),
        );
        let kind_available = |k: Kind| match k {
            Kind::Generic => has_generic,
            Kind::Gameplay => has_gameplay,
            Kind::Theme => has_theme,
        };
        let effective_tab = tab.filter(|&k| kind_available(k));
        let list: Vec<Entry> = available
            .into_iter()
            .filter(|e| {
                let in_tab = match e {
                    Entry::Roblox(t) => !mine && effective_tab.is_none_or(|k| t.kind == k),
                    Entry::Custom(_) => effective_tab.is_none(),
                };
                in_tab && !self.start.tpl.is_hidden(e) && self.matches(e.name())
            })
            .collect();

        self.start_template_drops(ui);

        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            Frame::new()
                .fill(theme::select_bg())
                .stroke(Stroke::new(1.0, theme::select()))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("Drop a .rbxl or .rbxlx file to add it as a template")
                            .color(theme::text()),
                    );
                });
            ui.add_space(10.0);
        }

        // Touch-friendly category filter pills.
        let show_reset = hidden_n > 0 || !self.start.tpl.order.is_empty();
        let avail_tabs_count = [
            true,
            has_generic,
            has_gameplay,
            has_theme,
            has_custom,
            show_reset,
        ]
        .into_iter()
        .filter(|&b| b)
        .count();

        if avail_tabs_count > 1 {
            egui::ScrollArea::horizontal()
                .id_salt("start_mobile_tpl_filters")
                .scroll_source(egui::scroll_area::ScrollSource::ALL)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for (k, label) in [
                            (None, "All"),
                            (Some(Kind::Generic), Kind::Generic.label()),
                            (Some(Kind::Gameplay), Kind::Gameplay.label()),
                            (Some(Kind::Theme), Kind::Theme.label()),
                        ] {
                            if k.is_some_and(|kind| !kind_available(kind)) {
                                continue;
                            }
                            if filter_pill(ui, label, !mine && effective_tab == k).clicked() {
                                todo.push(Do::TemplateTab(k));
                            }
                        }
                        if has_custom && filter_pill(ui, "My Templates", mine).clicked() {
                            todo.push(Do::TemplateMine);
                        }
                        if show_reset
                            && filter_pill(ui, "Reset", false)
                                .on_hover_text("Restore hidden templates and default order")
                                .clicked()
                        {
                            todo.push(Do::TemplateRestore);
                        }
                    });
                });
            ui.add_space(12.0);
        }

        if let Some((note, err)) = &self.start.tpl_note {
            ui.label(RichText::new(note).size(13.0).color(if *err { theme::warn() } else { theme::text_dim() }));
            ui.add_space(8.0);
        }

        let (cols, cs) = mobile_grid_metrics(ui.available_width(), compact);
        let tpl_key = format!("templates:{effective_tab:?}:{mine}");
        let shown = self.mobile_lazy_count(&tpl_key, cols, list.len());
        let add = !cfg!(target_arch = "wasm32") && effective_tab.is_none() && shown >= list.len();
        if list.is_empty() && effective_tab.is_some() {
            empty_state_card(
                ui,
                "layout-grid",
                "No templates here",
                "Try switching categories or resetting hidden templates.",
                |ui| {
                    if action_button(ui, Vec2::new(148.0, 40.0), "layout-grid", "Show All", true).clicked() {
                        todo.push(Do::TemplateTab(None));
                    }
                },
            );
            return;
        }

        mobile_grid(ui, compact, shown + usize::from(add), |ui, i, cs| {
            if i == shown {
                if mobile_add_card(ui, cs).clicked() {
                    todo.push(Do::TemplateAdd);
                }
                return;
            }
            self.mobile_template_card(ui, &list[i], cs, todo);
        });
        self.mobile_lazy_advance(ui, &tpl_key, cols, cs, shown, list.len(), None, false, false, todo);

        if !signed_in && !checking && signed_out_hidden > 0 {
            ui.add_space(4.0);
            Frame::new()
                .fill(card_bg())
                .stroke(Stroke::new(1.0, card_border()))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                        ui.painter().circle_filled(ir.center(), 15.0, accent_tint_bg());
                        ti::paint(
                            ui.painter(),
                            Rect::from_center_size(ir.center(), Vec2::splat(15.0)),
                            "cloud",
                            theme::accent(),
                        );
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(format!("{signed_out_hidden} more templates"))
                                    .size(13.5)
                                    .strong()
                                    .color(theme::text()),
                            );
                            ui.label(
                                RichText::new("Sign in to Roblox to unlock all templates.")
                                    .size(12.0)
                                    .color(theme::text_dim()),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if action_button(ui, Vec2::new(84.0, 34.0), "user", "Sign in", true).clicked() {
                                todo.push(Do::Account);
                            }
                        });
                    });
                });
        }
    }

    fn mobile_template_card(
        &mut self,
        ui: &mut egui::Ui,
        e: &Entry,
        cs: MobileCardSize,
        todo: &mut Vec<Do>,
    ) {
        let key = e.key();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(cs.w, cs.h), Sense::click());
        let thumb: Option<(egui::TextureId, Vec2)> = match e {
            Entry::Roblox(t) => self.start.icons.get(&t.universe_id).map(|x| (x.id(), x.size_vec2())),
            Entry::Custom(c) => c
                .thumb
                .clone()
                .or(c.preview.clone())
                .and_then(|p| self.template_thumb_sized(ui.ctx(), &p)),
        };
        let sub = match e {
            Entry::Roblox(t) => t.kind.label().to_string(),
            Entry::Custom(c) => c
                .source
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "My Template".into()),
        };
        let renaming = self.start.tpl_rename.as_ref().is_some_and(|(k, _)| *k == key);
        let active = resp.hovered() || resp.is_pointer_button_down_on();
        let title = if renaming { "" } else { e.name() };
        paint_mobile_card(ui, r, cs, active, title, &sub, |p, tr| {
            paint_full_bleed_thumb(p, tr, cs.radius, thumb, e.name());
            if matches!(e, Entry::Custom(_)) {
                paint_artwork_badge(p, tr, "Custom", theme::select());
            }
        });

        let tr = Rect::from_min_size(r.min, Vec2::new(r.width(), cs.thumb_h));
        if renaming {
            let tbox = Rect::from_min_size(
                Pos2::new(r.min.x + 8.0, tr.max.y + 7.0),
                Vec2::new(r.width() - 16.0, 24.0),
            );
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let (k, text) = self.start.tpl_rename.as_mut().unwrap();
            let k = k.clone();
            let te = ui.put(
                tbox,
                egui::TextEdit::singleline(text)
                    .font(FontId::proportional(13.5))
                    .margin(Margin::symmetric(6, 2)),
            );
            if !te.has_focus() && !te.lost_focus() && ui.memory(|m| m.focused().is_none()) {
                te.request_focus();
            }
            if te.lost_focus() {
                let name = if escape { e.name().to_string() } else { text.clone() };
                todo.push(Do::TemplateRename(k, name));
            }
        }

        if resp.clicked() {
            match e {
                Entry::Roblox(t) => todo.push(Do::Template(t.clone())),
                Entry::Custom(c) => todo.push(Do::TemplateCustom(c.clone())),
            }
        }
        resp.context_menu(|ui| {
            if ui.button("Open").clicked() {
                match e {
                    Entry::Roblox(t) => todo.push(Do::Template(t.clone())),
                    Entry::Custom(c) => todo.push(Do::TemplateCustom(c.clone())),
                }
                ui.close();
            }
            if let Entry::Custom(c) = e {
                if ui.button("Rename").clicked() {
                    self.start.tpl_rename = Some((key.clone(), c.name.clone()));
                    ui.close();
                }
                if ui.button("Set thumbnail…").clicked() {
                    todo.push(Do::TemplateThumb(key.clone()));
                    ui.close();
                }
                if ui.button("Replace place file…").clicked() {
                    todo.push(Do::TemplateReplace(key.clone()));
                    ui.close();
                }
                if ui.button("Copy original path").clicked() {
                    todo.push(Do::Copy(c.source.display().to_string()));
                    ui.close();
                }
            }
            if let Entry::Roblox(t) = e {
                if ui.button("Copy place ID").clicked() {
                    todo.push(Do::Copy(t.place_id.to_string()));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Hide").clicked() {
                todo.push(Do::TemplateHide(key.clone(), true));
                ui.close();
            }
            if matches!(e, Entry::Custom(_)) {
                let armed = self.start.tpl_remove.as_deref() == Some(key.as_str());
                let label = RichText::new(if armed { "Tap again to remove" } else { "Remove…" })
                    .color(theme::error());
                if ui.button(label).clicked() {
                    todo.push(Do::TemplateRemove(key.clone()));
                    if armed {
                        ui.close();
                    }
                }
            }
        });
    }

    // ── Recent Roblox places tab ─────────────────────────────────────────────

    fn mobile_recent_view(&mut self, ui: &mut egui::Ui, compact: bool, todo: &mut Vec<Do>) {
        let recent: Vec<_> = self
            .cloud
            .cache
            .recent()
            .into_iter()
            .filter(|r| self.matches(&r.origin.name) || self.matches(&r.origin.experience))
            .collect();
        if recent.is_empty() {
            empty_state_card(
                ui,
                "clock",
                "No recent places yet",
                "Places you open from Roblox will appear here for one-tap access.",
                |ui| {
                    if action_button(ui, Vec2::new(172.0, 42.0), "layout-grid", "Browse Templates", true).clicked() {
                        self.start.mobile_tab = MobileTab::Templates;
                    }
                },
            );
            return;
        }
        section_heading(ui, "Recent Places", Some(recent.len().to_string()), None);
        self.mobile_recent_grid(ui, compact, &recent, false, todo);
    }

    /// Current progressive reveal count for `key` (starts with ~3 rows so only a
    /// lean initial batch + small offscreen buffer renders up front).
    fn mobile_lazy_count(&self, key: &str, cols: usize, total: usize) -> usize {
        let initial = (cols * 3).max(6);
        let cur = self.start.mobile_revealed.get(key).copied().unwrap_or(initial);
        cur.max(initial).min(total)
    }

    /// Scroll-triggered lazy reveal and remote page fetch: when the bottom of the
    /// rendered grid enters the offscreen lookahead buffer (`~1.1` card heights
    /// below `clip_rect`), automatically reveals the next batch or requests the
    /// next remote page.
    #[allow(clippy::too_many_arguments)]
    fn mobile_lazy_advance(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        cols: usize,
        cs: MobileCardSize,
        shown: usize,
        total: usize,
        remote: Option<ExperienceSource>,
        more: bool,
        loading: bool,
        todo: &mut Vec<Do>,
    ) {
        let end_y = ui.cursor().top();
        let lookahead = cs.h * 1.1;
        if end_y <= ui.clip_rect().max.y + lookahead {
            if shown < total {
                let step = (cols * 2).max(4);
                let next = (shown + step).min(total);
                self.start.mobile_revealed.insert(key.to_string(), next);
                ui.ctx().request_repaint();
            } else if let Some(src) = remote {
                if more && !loading {
                    todo.push(Do::More(src));
                }
            }
        }
        if loading && shown >= total {
            mobile_loading_footer(ui, "Loading more…");
        }
    }

    fn mobile_recent_grid(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        recent: &[rustudio_account::cloud::RecentPlace],
        unbounded: bool,
        todo: &mut Vec<Do>,
    ) {
        let (cols, cs) = mobile_grid_metrics(ui.available_width(), compact);
        let shown = if unbounded {
            recent.len()
        } else {
            self.mobile_lazy_count("recent", cols, recent.len())
        };
        let clip = ui.clip_rect();
        let icon_buffer = cs.h * 1.1;
        let now = unix_now();
        let mut missing: Vec<u64> = Vec::new();
        mobile_grid(ui, compact, shown, |ui, i, cs| {
            let o = &recent[i].origin;
            let is_sub_place = o.root_place_id > 0 && o.place_id != o.root_place_id;
            let sub = if is_sub_place && !o.experience.is_empty() {
                format!("{} · {}", o.experience, ago(now, recent[i].opened_at))
            } else {
                format!("Opened {}", ago(now, recent[i].opened_at))
            };
            let icon = self.start.icons.get(&o.universe_id).map(|t| (t.id(), t.size_vec2()));
            let r = mobile_card(ui, cs, &o.name, &sub, |p, rect| {
                paint_full_bleed_thumb(p, rect, cs.radius, icon, &o.name);
                if is_sub_place {
                    paint_artwork_badge(p, rect, "Sub-place", theme::select());
                }
            });
            if rect_near_viewport(r.rect, clip, icon_buffer)
                && !self.start.icons_asked.contains(&o.universe_id)
                && !missing.contains(&o.universe_id)
            {
                missing.push(o.universe_id);
            }
            if r.clicked() {
                todo.push(Do::Cloud(o.place_id, false));
            }
            r.context_menu(|ui| {
                if ui.button("Open").clicked() {
                    todo.push(Do::Cloud(o.place_id, false));
                    ui.close();
                }
                if is_sub_place && ui.button("Open start place").clicked() {
                    todo.push(Do::Cloud(o.root_place_id, false));
                    ui.close();
                }
                if ui.button("Open a local copy").clicked() {
                    todo.push(Do::Cloud(o.place_id, true));
                    ui.close();
                }
                if ui.button("Copy place ID").clicked() {
                    todo.push(Do::Copy(o.place_id.to_string()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Remove from Recent").clicked() {
                    todo.push(Do::Forget(o.place_id));
                    ui.close();
                }
            });
        });
        if !missing.is_empty() && self.game.account.signed_in() {
            self.start_icons(missing);
        }
        if !unbounded {
            self.mobile_lazy_advance(ui, "recent", cols, cs, shown, recent.len(), None, false, false, todo);
        }
    }

    // ── My Experiences / Shared with Me tabs ─────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn mobile_experience_view(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        key: &str,
        title: &str,
        src: ExperienceSource,
        empty_icon: &str,
        empty_title: &str,
        empty_body: &str,
        todo: &mut Vec<Do>,
    ) {
        let more = self.start.lists.get(&src).is_some_and(|p| p.more);
        let count = self
            .listing_count(src)
            .map(|n| if more { format!("{n}+") } else { n.to_string() });
        let list: Listing = self.start.lists.get(&src).and_then(|p| p.list.clone());
        match &list {
            None => {
                self.mobile_signed_out_or_loading_card(ui, empty_icon, title, todo);
            }
            Some(Err(e)) => {
                empty_state_card(ui, empty_icon, title, e, |ui| {
                    if !self.game.account.signed_in() && !self.game.account.checking() {
                        if action_button(ui, Vec2::new(172.0, 42.0), "user", "Sign in to Roblox", true).clicked() {
                            todo.push(Do::Account);
                        }
                    } else if action_button(ui, Vec2::new(132.0, 40.0), "refresh", "Try Again", false).clicked() {
                        todo.push(Do::Refresh);
                    }
                });
            }
            Some(Ok(v)) if v.is_empty() => {
                if self.start.busy() {
                    self.mobile_loading_card(ui, title);
                } else {
                    empty_state_card(ui, empty_icon, empty_title, empty_body, |ui| {
                        if action_button(ui, Vec2::new(152.0, 42.0), "plus", "New Place", true).clicked() {
                            todo.push(Do::Template(self.start.default_template()));
                        }
                    });
                }
            }
            Some(Ok(v)) => {
                section_heading(ui, title, count, None);
                self.mobile_experience_grid(ui, compact, key, src, v, false, true, todo);
            }
        }
    }

    fn mobile_signed_out_or_loading_card(
        &self,
        ui: &mut egui::Ui,
        icon: &str,
        title: &str,
        todo: &mut Vec<Do>,
    ) {
        if self.game.account.signed_in() {
            self.mobile_loading_card(ui, title);
        } else if self.game.account.checking() {
            empty_state_card(
                ui,
                icon,
                title,
                "Checking your Roblox session…",
                |ui| {
                    ui.spinner();
                },
            );
        } else {
            empty_state_card(
                ui,
                icon,
                title,
                &signed_out(),
                |ui| {
                    if action_button(ui, Vec2::new(176.0, 44.0), "user", "Sign in to Roblox", true).clicked() {
                        todo.push(Do::Account);
                    }
                },
            );
        }
    }

    fn mobile_loading_card(&self, ui: &mut egui::Ui, title: &str) {
        empty_state_card(
            ui,
            "cloud",
            title,
            "Loading your experiences from Roblox…",
            |ui| {
                ui.spinner();
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn mobile_experience_grid(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        key: &str,
        src: ExperienceSource,
        raw_exps: &[Experience],
        unbounded: bool,
        auto_paginate: bool,
        todo: &mut Vec<Do>,
    ) {
        let exps: Vec<&Experience> = raw_exps.iter().filter(|e| self.matches(&e.name)).collect();
        if exps.is_empty() {
            return;
        }
        let (cols, cs) = mobile_grid_metrics(ui.available_width(), compact);
        let shown = if unbounded {
            exps.len()
        } else if auto_paginate {
            self.mobile_lazy_count(key, cols, exps.len())
        } else {
            // Multi-group overview ("All" in Groups tab): cap to 2 rows per group
            // until the user taps a specific group to browse all of its places.
            exps.len().min((cols * 2).max(4))
        };

        let clip = ui.clip_rect();
        let icon_buffer = cs.h * 1.1;
        let mut missing: Vec<u64> = Vec::new();
        mobile_grid(ui, compact, shown, |ui, i, cs| {
            let e = exps[i];
            let sub = if e.updated.is_empty() {
                creator(e)
            } else {
                format!("Updated {}", e.updated.get(..10).unwrap_or(&e.updated))
            };
            let icon = self.start.icons.get(&e.id).map(|t| (t.id(), t.size_vec2()));
            let r = mobile_card(ui, cs, &e.name, &sub, |p, rect| {
                paint_full_bleed_thumb(p, rect, cs.radius, icon, &e.name);
                if e.team_create == Some(true) {
                    paint_artwork_badge(p, rect, "Team Create", theme::success());
                }
            });
            if rect_near_viewport(r.rect, clip, icon_buffer)
                && !self.start.icons_asked.contains(&e.id)
                && !missing.contains(&e.id)
            {
                missing.push(e.id);
            }
            if r.clicked() {
                if let Some(p) = e.root_place_id {
                    todo.push(Do::Cloud(p, false));
                }
            }
            r.context_menu(|ui| {
                if let Some(p) = e.root_place_id {
                    if ui.button("Open").clicked() {
                        todo.push(Do::Cloud(p, false));
                        ui.close();
                    }
                    if ui.button("Open a local copy").clicked() {
                        todo.push(Do::Cloud(p, true));
                        ui.close();
                    }
                    if ui.button("Copy start place ID").clicked() {
                        todo.push(Do::Copy(p.to_string()));
                        ui.close();
                    }
                }
                if ui.button("Copy universe ID").clicked() {
                    todo.push(Do::Copy(e.id.to_string()));
                    ui.close();
                }
            });
        });
        if !missing.is_empty() {
            self.start_icons(missing);
        }

        if !unbounded && auto_paginate {
            let (more, loading) = self
                .start
                .lists
                .get(&src)
                .map_or((false, false), |p| (p.more, p.loading));
            self.mobile_lazy_advance(ui, key, cols, cs, shown, exps.len(), Some(src), more, loading, todo);
        }
    }

    // ── Local Files tab ──────────────────────────────────────────────────────

    fn mobile_files_view(&mut self, ui: &mut egui::Ui, portrait: bool, todo: &mut Vec<Do>) {
        let files: Vec<PathBuf> = self
            .ui
            .recent
            .iter()
            .filter(|p| self.matches(&p.display().to_string()))
            .cloned()
            .collect();

        if files.is_empty() {
            empty_state_card(
                ui,
                "folder-open",
                "No recent files",
                "Open a .rbxl / .rbxlx place file or a Rojo project folder from your device.",
                |ui| {
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        ui.horizontal(|ui| {
                            let total = ui.available_width().min(320.0);
                            let side = ((ui.available_width() - total) * 0.5).max(0.0);
                            if side > 0.0 {
                                ui.add_space(side);
                            }
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let bw = ((total - 8.0) * 0.5).floor().max(110.0);
                            if action_button(ui, Vec2::new(bw, 42.0), "file", "Open File…", true).clicked() {
                                todo.push(Do::OpenFile(None));
                            }
                            if action_button(ui, Vec2::new(bw, 42.0), "folder-open", "Folder…", false).clicked() {
                                todo.push(Do::OpenFolder);
                            }
                        });
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        if action_button(ui, Vec2::new(168.0, 42.0), "file", "Open File…", true).clicked() {
                            todo.push(Do::OpenFile(None));
                        }
                    }
                },
            );
            return;
        }

        if portrait {
            let w = ui.available_width();
            #[cfg(not(target_arch = "wasm32"))]
            {
                let half = ((w - 8.0) * 0.5).floor();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if action_button(ui, Vec2::new(half, 42.0), "file", "Open File…", true).clicked() {
                        todo.push(Do::OpenFile(None));
                    }
                    if action_button(ui, Vec2::new(half, 42.0), "folder-open", "Open Folder…", false).clicked() {
                        todo.push(Do::OpenFolder);
                    }
                });
            }
            #[cfg(target_arch = "wasm32")]
            {
                if action_button(ui, Vec2::new(w, 42.0), "file", "Open File…", true).clicked() {
                    todo.push(Do::OpenFile(None));
                }
            }
            ui.add_space(14.0);
        }

        section_heading(ui, "Recent Files", Some(files.len().to_string()), None);
        self.mobile_files_list(ui, &files, todo);
    }

    fn mobile_files_list(&mut self, ui: &mut egui::Ui, files: &[PathBuf], todo: &mut Vec<Do>) {
        let w = ui.available_width();
        ui.spacing_mut().item_spacing.y = 8.0;
        for p in files {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.display().to_string());
            let exists = p.exists();
            let is_dir = p.is_dir();
            let kind = if is_dir {
                "Folder".to_string()
            } else {
                p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| format!(".{e}"))
                    .unwrap_or_else(|| "File".into())
            };

            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 60.0), Sense::click());
            let active = exists && (resp.hovered() || resp.is_pointer_button_down_on());
            let painter = ui.painter();
            let cr = CornerRadius::same(12);
            painter.rect_filled(r, cr, if active { card_hover_bg() } else { card_bg() });
            painter.rect_stroke(
                r,
                cr,
                Stroke::new(1.0, if active { theme::select() } else { card_border() }),
                StrokeKind::Inside,
            );

            let badge = Rect::from_min_size(Pos2::new(r.min.x + 11.0, r.center().y - 19.0), Vec2::splat(38.0));
            painter.rect_filled(
                badge,
                CornerRadius::same(9),
                if exists { accent_tint_bg() } else { theme::panel_alt() },
            );
            ti::paint(
                painter,
                Rect::from_center_size(badge.center(), Vec2::splat(19.0)),
                if is_dir { "folder-open" } else { "file" },
                if exists { theme::accent() } else { theme::text_dim() },
            );

            let text_x = badge.max.x + 12.0;
            let text_max = (r.max.x - text_x - 30.0).max(60.0);
            let name_font = FontId::proportional(14.5);
            let elided_name = elide(painter, &name, &name_font, text_max);
            painter.text(
                Pos2::new(text_x, r.center().y - 9.0),
                Align2::LEFT_CENTER,
                elided_name,
                name_font,
                if exists { theme::text() } else { theme::text_dim() },
            );
            let sub = if exists {
                format!(
                    "{} · {}",
                    kind,
                    p.parent().map(|d| d.display().to_string()).unwrap_or_default()
                )
            } else {
                format!("Missing · {}", p.display())
            };
            let sub_font = FontId::proportional(12.0);
            let elided_sub = elide(painter, &sub, &sub_font, text_max);
            painter.text(
                Pos2::new(text_x, r.center().y + 10.0),
                Align2::LEFT_CENTER,
                elided_sub,
                sub_font,
                theme::text_dim(),
            );
            if exists {
                let chev = Rect::from_center_size(Pos2::new(r.max.x - 18.0, r.center().y), Vec2::splat(16.0));
                ti::paint(painter, chev, "chevron-right", theme::text_dim());
            }
            if active {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() && exists {
                if is_dir {
                    self.open_folder(p.clone(), true);
                } else {
                    todo.push(Do::OpenFile(Some(p.clone())));
                }
            }
            resp.context_menu(|ui| {
                if ui.add_enabled(exists, egui::Button::new("Open")).clicked() {
                    if is_dir {
                        self.open_folder(p.clone(), true);
                    } else {
                        todo.push(Do::OpenFile(Some(p.clone())));
                    }
                    ui.close();
                }
                if ui.button("Copy path").clicked() {
                    todo.push(Do::Copy(p.display().to_string()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Remove from Recent").clicked() {
                    todo.push(Do::ForgetFile(p.clone()));
                    ui.close();
                }
            });
        }
    }

    // ── Groups tab ───────────────────────────────────────────────────────────

    fn mobile_groups_view(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        visible_groups: &[GroupInfo],
        todo: &mut Vec<Do>,
    ) {
        if !self.game.account.signed_in() {
            self.mobile_signed_out_or_loading_card(ui, "users", "Group Experiences", todo);
            return;
        }
        if let Some(Err(e)) = &self.start.groups {
            empty_state_card(ui, "users", "Groups unavailable", e, |ui| {
                if action_button(ui, Vec2::new(132.0, 40.0), "refresh", "Try Again", false).clicked() {
                    todo.push(Do::Refresh);
                }
            });
            return;
        }
        if visible_groups.is_empty() {
            if self.start.busy() {
                self.mobile_loading_card(ui, "Group Experiences");
            } else {
                empty_state_card(
                    ui,
                    "users",
                    "No group experiences",
                    "Groups with experiences you can edit will appear here.",
                    |ui| {
                        if action_button(ui, Vec2::new(168.0, 42.0), "layout-grid", "Browse Templates", true).clicked() {
                            self.start.mobile_tab = MobileTab::Templates;
                        }
                    },
                );
            }
            return;
        }

        // Clean wrapped group picker pills (never clips group names mid-letter).
        if visible_groups.len() > 1 {
            section_heading(ui, "Groups", Some(visible_groups.len().to_string()), None);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                if filter_pill(ui, "All", self.start.mobile_group.is_none()).clicked() {
                    self.start.mobile_group = None;
                }
                for g in visible_groups {
                    let selected = self.start.mobile_group == Some(g.id);
                    if group_filter_pill(ui, g.id, &g.name, selected).clicked() {
                        self.start.mobile_group = Some(g.id);
                    }
                }
            });
            ui.add_space(16.0);
        }

        let single_group = visible_groups.len() == 1 || self.start.mobile_group.is_some();
        for g in visible_groups {
            if let Some(sel) = self.start.mobile_group {
                if sel != g.id {
                    continue;
                }
            }
            let src = ExperienceSource::Group(g.id);
            let more = self.start.lists.get(&src).is_some_and(|p| p.more);
            let count = self
                .listing_count(src)
                .map(|n| if more { format!("{n}+") } else { n.to_string() });
            section_heading(ui, &g.name, count, Some(g.id));
            let list: Listing = self.start.lists.get(&src).and_then(|p| p.list.clone());
            match &list {
                Some(Ok(v)) if !v.is_empty() => {
                    let key = format!("group:{}", g.id);
                    self.mobile_experience_grid(ui, compact, &key, src, v, false, single_group, todo);
                    ui.add_space(10.0);
                }
                _ => {
                    ui.label(RichText::new("Loading…").color(theme::text_dim()));
                    ui.add_space(10.0);
                }
            }
        }
    }

    // ── Unified cross-section search view ────────────────────────────────────

    fn mobile_search_results(
        &mut self,
        ui: &mut egui::Ui,
        compact: bool,
        visible_groups: &[GroupInfo],
        todo: &mut Vec<Do>,
    ) {
        let mut any = false;

        // 1. Matching Templates
        let signed_in = self.game.account.signed_in();
        let tpl_matches: Vec<Entry> = self
            .start
            .tpl
            .entries(&self.start.templates)
            .into_iter()
            .filter(|e| {
                let ok = match e {
                    Entry::Roblox(t) => signed_in || self.start.template_available_signed_out(t.place_id),
                    Entry::Custom(_) => true,
                };
                ok && !self.start.tpl.is_hidden(e) && self.matches(e.name())
            })
            .collect();
        if !tpl_matches.is_empty() {
            any = true;
            section_heading(ui, "Templates", Some(tpl_matches.len().to_string()), None);
            mobile_grid(ui, compact, tpl_matches.len(), |ui, i, cs| {
                self.mobile_template_card(ui, &tpl_matches[i], cs, todo);
            });
            ui.add_space(8.0);
        }

        // 2. Matching Recent Places
        let recent: Vec<_> = self
            .cloud
            .cache
            .recent()
            .into_iter()
            .filter(|r| self.matches(&r.origin.name) || self.matches(&r.origin.experience))
            .collect();
        if !recent.is_empty() {
            any = true;
            section_heading(ui, "Recent Places", Some(recent.len().to_string()), None);
            self.mobile_recent_grid(ui, compact, &recent, true, todo);
            ui.add_space(8.0);
        }

        // 3. Matching Local Files
        let files: Vec<PathBuf> = self
            .ui
            .recent
            .iter()
            .filter(|p| self.matches(&p.display().to_string()))
            .cloned()
            .collect();
        if !files.is_empty() {
            any = true;
            section_heading(ui, "Recent Files", Some(files.len().to_string()), None);
            self.mobile_files_list(ui, &files, todo);
            ui.add_space(12.0);
        }

        // 4. Matching Experiences (Mine, Shared, Groups)
        let mut sources: Vec<(String, String, ExperienceSource, Option<u64>)> = vec![
            ("mine".into(), "My Experiences".into(), ExperienceSource::Mine, None),
            ("shared".into(), "Shared with Me".into(), ExperienceSource::Shared, None),
        ];
        for g in visible_groups {
            sources.push((
                format!("group:{}", g.id),
                g.name.clone(),
                ExperienceSource::Group(g.id),
                Some(g.id),
            ));
        }
        for (key, title, src, gid) in sources {
            let list: Listing = self.start.lists.get(&src).and_then(|p| p.list.clone());
            if let Some(Ok(v)) = &list {
                let matched_n = v.iter().filter(|e| self.matches(&e.name)).count();
                if matched_n > 0 {
                    any = true;
                    section_heading(ui, &title, Some(matched_n.to_string()), gid);
                    self.mobile_experience_grid(ui, compact, &key, src, v, true, false, todo);
                    ui.add_space(8.0);
                }
            }
        }

        if !any {
            let q = self.start.search.trim().to_string();
            empty_state_card(
                ui,
                "search",
                "No matches found",
                &format!("Nothing matched \"{q}\" across templates, places, or files."),
                |ui| {
                    if action_button(ui, Vec2::new(148.0, 40.0), "x", "Clear Search", false).clicked() {
                        self.start.search.clear();
                    }
                },
            );
        }
    }
}

/// Group filter chip with rounded group icon + full elided name (never clipped mid-word).
fn group_filter_pill(ui: &mut egui::Ui, group_id: u64, name: &str, selected: bool) -> egui::Response {
    let font = FontId::proportional(13.0);
    let max_text_w = (ui.available_width() - 56.0).clamp(90.0, 220.0);
    let shown = elide(ui.painter(), name, &font, max_text_w);
    let tw = ui.painter().layout_no_wrap(shown.clone(), font.clone(), theme::text()).size().x;
    let w = (20.0 + 8.0 + tw + 20.0).min(ui.available_width());
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
    let cr = CornerRadius::same(17);
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    if selected {
        ui.painter().rect_filled(r, cr, theme::accent());
    } else {
        ui.painter().rect_filled(r, cr, if active { card_hover_bg() } else { chip_bg() });
        ui.painter().rect_stroke(
            r,
            cr,
            Stroke::new(1.0, if active { theme::select() } else { card_border() }),
            StrokeKind::Inside,
        );
    }
    let icon_rect = Rect::from_min_size(Pos2::new(r.min.x + 8.0, r.center().y - 10.0), Vec2::splat(20.0));
    crate::group_icons::paint(ui, icon_rect, group_id);
    ui.painter().text(
        Pos2::new(icon_rect.max.x + 7.0, r.center().y),
        Align2::LEFT_CENTER,
        shown,
        font,
        if selected { accent_fg() } else { theme::text() },
    );
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Navigation item inside the landscape / tablet mobile left rail.
fn rail_nav_row(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    icon: Option<&str>,
    group_id: Option<u64>,
    label: &str,
    selected: bool,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let active = resp.hovered() || resp.is_pointer_button_down_on();
    let cr = CornerRadius::same(9);
    if selected {
        ui.painter().rect_filled(r, cr, accent_tint_bg());
        let bar = Rect::from_min_max(
            Pos2::new(r.min.x + 2.0, r.min.y + 8.0),
            Pos2::new(r.min.x + 5.0, r.max.y - 8.0),
        );
        ui.painter().rect_filled(bar, CornerRadius::same(2), theme::accent());
    } else if active {
        ui.painter().rect_filled(r, cr, card_hover_bg().gamma_multiply(0.75));
    }

    let indent = group_id.is_some();
    let mut x = r.min.x + if indent { 22.0 } else { 12.0 };
    if let Some(icon_name) = icon {
        let ir = Rect::from_center_size(Pos2::new(x + 8.0, r.center().y), Vec2::splat(16.0));
        ti::paint(
            ui.painter(),
            ir,
            icon_name,
            if selected { theme::accent() } else { theme::text_dim() },
        );
        x += 24.0;
    } else if let Some(gid) = group_id {
        let ir = Rect::from_min_size(Pos2::new(x, r.center().y - 9.0), Vec2::splat(18.0));
        crate::group_icons::paint(ui, ir, gid);
        x += 25.0;
    }

    let font = FontId::proportional(if indent { 13.0 } else { 13.5 });
    let shown = elide(ui.painter(), label, &font, (r.max.x - x - 8.0).max(30.0));
    let fg = if selected {
        theme::text()
    } else if indent {
        theme::text_dim()
    } else {
        theme::text()
    };
    ui.painter().text(Pos2::new(x, r.center().y), Align2::LEFT_CENTER, shown, font, fg);
    if active {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_uv_preserves_full_square_thumbnail_without_cropping() {
        let r = Rect::from_min_size(Pos2::ZERO, Vec2::new(195.0, 195.0));
        let uv = cover_uv(Vec2::new(256.0, 256.0), r);
        assert!((uv.min.x - 0.0).abs() < 1e-5);
        assert!((uv.max.x - 1.0).abs() < 1e-5);
        assert!((uv.min.y - 0.0).abs() < 1e-5);
        assert!((uv.max.y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn mobile_grid_metrics_scales_square_cards_across_viewports() {
        let (cols_360, cs_360) = mobile_grid_metrics(336.0, true);
        assert_eq!(cols_360, 2);
        assert_eq!(cs_360.thumb_h, cs_360.w);
        assert!(cs_360.w >= 160.0 && cs_360.w * 2.0 + cs_360.gap <= 336.5);

        let (cols_430, cs_430) = mobile_grid_metrics(402.0, false);
        assert_eq!(cols_430, 2);
        assert_eq!(cs_430.thumb_h, cs_430.w);
        assert!(cs_430.w >= 190.0 && cs_430.w * 2.0 + cs_430.gap <= 402.5);

        let (cols_land, cs_land) = mobile_grid_metrics(702.0, false);
        assert_eq!(cols_land, 4);
        assert_eq!(cs_land.thumb_h, cs_land.w);
        assert!(cs_land.w >= 160.0 && cs_land.w * 4.0 + cs_land.gap * 3.0 <= 702.5);
    }

    #[test]
    fn mobile_default_tab_is_recent() {
        assert_eq!(MobileTab::default(), MobileTab::Recent);
    }
}
