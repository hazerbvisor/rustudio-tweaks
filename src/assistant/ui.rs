//! Native egui UI for Roblox's AI Assistant panel and top-bar toggle button.
//!
//! Styled after Roblox Studio's modern Assistant panel: minimal single-row
//! thread header, clean unboxed assistant typography on the dark panel canvas,
//! subtle inline tool disclosures, and a unified rounded bottom composer card
//! with frameless input, mode pill (`Agent ▾` / `Plan ▾`), and circular send/stop.

use egui::{
    Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Pos2, Rect, RichText,
    Sense, Stroke, StrokeKind, Vec2,
};
use rustudio_account::assistant::AssistantMode;
use rustudio_engine::{theme, ti};

use crate::app::{Editor, Tab};
use crate::mcp::tree;

use super::{
    ActiveToolKind, AssistantProvider, ConnState, ContextSnapshot, ToolCallRecord, ToolCallStatus,
};

const OK_GREEN: Color32 = Color32::from_rgb(78, 201, 120);
pub(crate) const ASSISTANT_INPUT_ID: &str = "assistant_composer_input";
pub(crate) const ASSISTANT_INPUT_RECT_KEY: &str = "assistant_composer_input_rect";
pub(crate) const ASSISTANT_FOCUS_FRAME_KEY: &str = "assistant_input_focus_frame";
pub(crate) const ASSISTANT_SELECT_EDIT_ID: &str = "assistant_msg_select_edit";
pub(crate) const ASSISTANT_SELECT_RECT_KEY: &str = "assistant_msg_select_rect";
const ASSISTANT_SELECT_MSG_KEY: &str = "assistant_msg_select_key";

fn assistant_copy_text(ctx: &egui::Context, text: String) {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::{JsCast, JsValue};
        let copied = web_sys::window()
            .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("__rswCopyText")).ok())
            .and_then(|v| v.dyn_into::<js_sys::Function>().ok())
            .and_then(|f| f.call1(&JsValue::NULL, &JsValue::from_str(&text)).ok())
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if copied {
            return;
        }
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    crate::android_bridge::clipboard_set(&text);
    ctx.copy_text(text);
}

#[derive(Clone, Default)]
struct TextEditLongPressState {
    /// `(start_time_s, origin, already_fired)` while finger is held on the field.
    hold: Option<(f64, Pos2, bool)>,
    /// Anchor position of the floating Paste/Copy/Cut/Select All pill when open.
    open_at: Option<Pos2>,
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn paste_text_into_edit(
    ctx: &egui::Context,
    edit_id: egui::Id,
    text: &mut String,
    clip: &str,
    single_line: bool,
) -> bool {
    let mut normalized = clip.replace("\r\n", "\n").replace('\r', "\n");
    if single_line {
        normalized = normalized.replace('\n', " ");
    }
    if normalized.is_empty() {
        return false;
    }
    let total_chars = text.chars().count();
    let mut state = egui::TextEdit::load_state(ctx, edit_id).unwrap_or_default();
    let (start_c, end_c) = state
        .cursor
        .char_range()
        .map(|r| {
            let [a, b] = r.sorted_cursors();
            (usize::from(a.index).min(total_chars), usize::from(b.index).min(total_chars))
        })
        .unwrap_or((total_chars, total_chars));
    let start_b = char_to_byte_idx(text, start_c);
    let end_b = char_to_byte_idx(text, end_c);
    text.replace_range(start_b..end_b, &normalized);
    let new_cursor = start_c + normalized.chars().count();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(
            new_cursor,
        ))));
    egui::TextEdit::store_state(ctx, edit_id, state);
    ctx.memory_mut(|m| m.request_focus(edit_id));
    true
}

/// Touch long-press (and desktop right-click) floating `Paste | Copy | Cut | Select All`
/// menu for AI Assistant `TextEdit` fields. Returns `true` if `text` was modified.
fn assistant_text_edit_long_press_menu(
    ui: &mut egui::Ui,
    resp: &egui::Response,
    text: &mut String,
    single_line: bool,
    password: bool,
) -> bool {
    const HOLD_SECS: f64 = 0.42;
    const MAX_DRIFT_DP: f32 = 10.0;

    let ctx = ui.ctx();
    let state_key = egui::Id::new(("assistant_text_lp", resp.id));
    let mut st: TextEditLongPressState = ctx
        .data(|d| d.get_temp::<TextEditLongPressState>(state_key))
        .unwrap_or_default();

    let (now, primary_down, primary_pressed, press_origin, cur_pos, esc) = ctx.input(|i| {
        (
            i.time,
            i.pointer.primary_down(),
            i.pointer.primary_pressed(),
            i.pointer.press_origin(),
            i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            i.key_pressed(egui::Key::Escape),
        )
    });

    if resp.secondary_clicked() {
        let anchor = cur_pos.unwrap_or_else(|| resp.rect.center_top());
        st.open_at = Some(anchor);
        st.hold = None;
    } else if primary_down {
        let inside = resp.is_pointer_button_down_on()
            || press_origin.is_some_and(|o| resp.rect.contains(o));
        if inside {
            match st.hold {
                Some((started, origin, fired)) => {
                    if !fired {
                        if cur_pos.is_some_and(|p| p.distance(origin) > MAX_DRIFT_DP) {
                            st.hold = None;
                        } else if now - started >= HOLD_SECS {
                            st.hold = Some((started, origin, true));
                            st.open_at = Some(origin);
                            crate::android_bridge::haptic(crate::android_bridge::HapticKind::Click);
                            ctx.request_repaint();
                        } else {
                            ctx.request_repaint_after(std::time::Duration::from_millis(32));
                        }
                    }
                }
                None => {
                    if let Some(origin) = press_origin.or(cur_pos).filter(|o| resp.rect.contains(*o)) {
                        st.hold = Some((now, origin, false));
                        ctx.request_repaint_after(std::time::Duration::from_millis(40));
                    }
                }
            }
        } else {
            st.hold = None;
        }
    } else {
        st.hold = None;
    }

    let mut modified = false;
    if let Some(anchor) = st.open_at {
        let screen = ctx.content_rect();
        let pill_h = 34.0;
        let est_w = if text.is_empty() { 82.0 } else { 236.0 };
        let pos = Pos2::new(
            (anchor.x - est_w * 0.5).clamp(screen.min.x + 8.0, (screen.max.x - est_w - 8.0).max(screen.min.x + 8.0)),
            (anchor.y - pill_h - 14.0).clamp(screen.min.y + 8.0, (screen.max.y - pill_h - 8.0).max(screen.min.y + 8.0)),
        );

        let mut close_menu = esc;
        let area_resp = egui::Area::new(egui::Id::new(("assistant_text_lp_popup", resp.id)))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .interactable(true)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(composer_bg())
                    .stroke(Stroke::new(1.0, composer_border_focus()))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let btn_h = 26.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Paste")
                                            .size(12.5)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(theme::accent())
                                    .corner_radius(CornerRadius::same(7))
                                    .min_size(Vec2::new(54.0, btn_h)),
                                )
                                .clicked()
                            {
                                if let Some(clip) = crate::android_bridge::clipboard_get() {
                                    if paste_text_into_edit(ctx, resp.id, text, &clip, single_line) {
                                        modified = true;
                                        crate::android_bridge::haptic(
                                            crate::android_bridge::HapticKind::Tick,
                                        );
                                    }
                                }
                                close_menu = true;
                            }
                            if !text.is_empty() && !password {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Copy").size(12.5).color(text_bright()),
                                        )
                                        .fill(pill_bg())
                                        .corner_radius(CornerRadius::same(7))
                                        .min_size(Vec2::new(48.0, btn_h)),
                                    )
                                    .clicked()
                                {
                                    let slice = egui::TextEdit::load_state(ctx, resp.id)
                                        .and_then(|s| s.cursor.char_range())
                                        .and_then(|range| {
                                            let [a, b] = range.sorted_cursors();
                                            let ai = usize::from(a.index);
                                            let bi = usize::from(b.index);
                                            if ai < bi {
                                                let total = text.chars().count();
                                                let sb = char_to_byte_idx(text, ai.min(total));
                                                let eb = char_to_byte_idx(text, bi.min(total));
                                                Some(text[sb..eb].to_string())
                                            } else {
                                                None
                                            }
                                        })
                                        .unwrap_or_else(|| text.clone());
                                    assistant_copy_text(ctx, slice);
                                    crate::android_bridge::haptic(
                                        crate::android_bridge::HapticKind::Tick,
                                    );
                                    close_menu = true;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Cut").size(12.5).color(text_bright()),
                                        )
                                        .fill(pill_bg())
                                        .corner_radius(CornerRadius::same(7))
                                        .min_size(Vec2::new(42.0, btn_h)),
                                    )
                                    .clicked()
                                {
                                    let total = text.chars().count();
                                    let mut edit_st =
                                        egui::TextEdit::load_state(ctx, resp.id).unwrap_or_default();
                                    let (sc, ec) = edit_st
                                        .cursor
                                        .char_range()
                                        .and_then(|r| {
                                            let [a, b] = r.sorted_cursors();
                                            let ai = usize::from(a.index);
                                            let bi = usize::from(b.index);
                                            (ai < bi).then_some((ai.min(total), bi.min(total)))
                                        })
                                        .unwrap_or((0, total));
                                    let sb = char_to_byte_idx(text, sc);
                                    let eb = char_to_byte_idx(text, ec);
                                    let cut = text[sb..eb].to_string();
                                    assistant_copy_text(ctx, cut);
                                    text.replace_range(sb..eb, "");
                                    edit_st.cursor.set_char_range(Some(
                                        egui::text::CCursorRange::one(egui::text::CCursor::new(sc)),
                                    ));
                                    egui::TextEdit::store_state(ctx, resp.id, edit_st);
                                    modified = true;
                                    crate::android_bridge::haptic(
                                        crate::android_bridge::HapticKind::Tick,
                                    );
                                    close_menu = true;
                                }
                            }
                            if !text.is_empty() {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("All").size(12.5).color(text_bright()),
                                        )
                                        .fill(pill_bg())
                                        .corner_radius(CornerRadius::same(7))
                                        .min_size(Vec2::new(36.0, btn_h)),
                                    )
                                    .clicked()
                                {
                                    let mut edit_st =
                                        egui::TextEdit::load_state(ctx, resp.id).unwrap_or_default();
                                    let chars = text.chars().count();
                                    edit_st.cursor.set_char_range(Some(
                                        egui::text::CCursorRange::two(
                                            egui::text::CCursor::new(0),
                                            egui::text::CCursor::new(chars),
                                        ),
                                    ));
                                    egui::TextEdit::store_state(ctx, resp.id, edit_st);
                                    ctx.memory_mut(|m| m.request_focus(resp.id));
                                    close_menu = true;
                                }
                            }
                        });
                    });
            });

        let popup_rect = area_resp.response.rect;
        if primary_pressed
            && st.hold.is_none_or(|(_, _, fired)| !fired)
            && cur_pos.is_some_and(|p| !popup_rect.contains(p))
        {
            close_menu = true;
        }
        if close_menu {
            st.open_at = None;
        }
    }

    ctx.data_mut(|d| d.insert_temp(state_key, st));
    modified
}

fn assistant_mark_copied(ctx: &egui::Context, key: &str) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(("assistant_copied_at", key.to_string())), now));
    ctx.request_repaint_after(std::time::Duration::from_millis(1600));
}

fn assistant_is_copied(ctx: &egui::Context, key: &str) -> bool {
    let now = ctx.input(|i| i.time);
    ctx.data(|d| d.get_temp::<f64>(egui::Id::new(("assistant_copied_at", key.to_string()))))
        .is_some_and(|t| now >= t && (now - t) < 1.5)
}

fn render_selectable_message_box(ui: &mut egui::Ui, msg_key: &str, text: &str) {
    let select_id = egui::Id::new(ASSISTANT_SELECT_EDIT_ID);
    let mut close_select = false;
    let mut copy_selected = false;
    let mut select_all = false;

    Frame::new()
        .fill(composer_bg())
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(1.0, composer_border_focus()))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(100.0));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let copied = assistant_is_copied(ui.ctx(), msg_key);
                let copy_lbl = if copied { "Copied!" } else { "Copy Selection" };
                if pill_button(ui, copy_lbl, theme::accent(), Color32::WHITE).clicked() {
                    copy_selected = true;
                }
                if pill_button(ui, "Select All", pill_bg(), text_bright()).clicked() {
                    select_all = true;
                }
                if pill_button(ui, "Done", pill_bg(), text_muted()).clicked() {
                    close_select = true;
                }
            });
            ui.add_space(6.0);
            let mut ro: &str = text;
            let resp = ui.add(
                egui::TextEdit::multiline(&mut ro)
                    .id(select_id)
                    .drag_to_select(Some(true))
                    .frame(Frame::NONE)
                    .font(FontId::proportional(13.0))
                    .text_color(text_bright())
                    .desired_width(f32::INFINITY),
            );
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new(ASSISTANT_SELECT_RECT_KEY), resp.rect);
            });
            if select_all {
                let mut state = egui::TextEdit::load_state(ui.ctx(), select_id).unwrap_or_default();
                let chars = text.chars().count();
                state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(chars),
                )));
                egui::TextEdit::store_state(ui.ctx(), select_id, state);
                ui.ctx().memory_mut(|m| m.request_focus(select_id));
            }
            if copy_selected {
                let selected_slice = egui::TextEdit::load_state(ui.ctx(), select_id)
                    .and_then(|st| st.cursor.char_range())
                    .and_then(|range| {
                        let [min, max] = range.sorted_cursors();
                        if min.index < max.index {
                            let s: String = text
                                .chars()
                                .skip(min.index.into())
                                .take((max.index - min.index).into())
                                .collect();
                            (!s.is_empty()).then_some(s)
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| text.to_string());
                assistant_copy_text(ui.ctx(), selected_slice);
                assistant_mark_copied(ui.ctx(), msg_key);
            }
        });

    if close_select {
        ui.ctx().data_mut(|d| {
            d.remove_temp::<String>(egui::Id::new(ASSISTANT_SELECT_MSG_KEY));
            d.remove::<Rect>(egui::Id::new(ASSISTANT_SELECT_RECT_KEY));
        });
        ui.ctx().memory_mut(|m| {
            if m.focused() == Some(select_id) {
                m.surrender_focus(select_id);
            }
        });
    }
}

fn render_message_actions(ui: &mut egui::Ui, msg_key: &str, text: &str, align_right: bool) {
    if text.trim().is_empty() {
        return;
    }
    let copied = assistant_is_copied(ui.ctx(), msg_key);
    let draw_btns = |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let copy_lbl = if copied { "Copied" } else { "Copy" };
        if ui
            .add(
                egui::Button::new(
                    RichText::new(copy_lbl)
                        .size(10.5)
                        .color(if copied { OK_GREEN } else { text_faint() }),
                )
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(4)),
            )
            .clicked()
        {
            assistant_copy_text(ui.ctx(), text.to_string());
            assistant_mark_copied(ui.ctx(), msg_key);
        }
        if ui
            .add(
                egui::Button::new(RichText::new("Select").size(10.5).color(text_faint()))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(4)),
            )
            .clicked()
        {
            ui.ctx().data_mut(|d| {
                d.insert_temp(egui::Id::new(ASSISTANT_SELECT_MSG_KEY), msg_key.to_string());
            });
        }
    };
    if align_right {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), draw_btns);
        });
    } else {
        ui.horizontal(draw_btns);
    }
}

fn ensure_assistant_ime_output(ctx: &egui::Context, rect: Rect, clip: Rect) {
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
#[inline]
fn canvas_bg() -> Color32 { theme::panel() }
#[inline] fn border_subtle() -> Color32 { theme::divider() }
#[inline] fn composer_bg() -> Color32 { theme::panel_dark() }
#[inline] fn composer_border() -> Color32 { theme::divider() }
#[inline] fn composer_border_focus() -> Color32 { theme::accent() }
#[inline] fn pill_bg() -> Color32 { theme::panel_alt() }
#[inline] fn pill_hover() -> Color32 { theme::hover_bg() }
#[inline] fn user_bubble_bg() -> Color32 { theme::panel_alt() }
#[inline] fn code_bg() -> Color32 { theme::bg() }
#[inline] fn code_header_bg() -> Color32 { theme::panel_dark() }
#[inline] fn text_bright() -> Color32 { theme::text() }
#[inline] fn text_muted() -> Color32 { theme::text_dim() }
#[inline] fn text_faint() -> Color32 { theme::text_dim() }

impl Editor {
    fn assistant_status_dot(&self) -> (Color32, String) {
        if let Some(retry) = &self.assistant.pending_retry {
            return (
                theme::warn(),
                format!("Retrying ({}/{})…", retry.attempt, super::MAX_TRANSIENT_RETRIES),
            );
        }
        if self.assistant.is_busy() {
            return (theme::select(), "Working…".into());
        }
        if self.assistant.byok.provider.is_byok() {
            let prov = self.assistant.byok.provider.label();
            let model = self.assistant.byok.active_model();
            return if self.assistant.byok.is_byok_ready() {
                (OK_GREEN, format!("{prov} ({model}) · Full MCP"))
            } else {
                (theme::warn(), format!("{prov}: API key needed"))
            };
        }
        roblox_conn_status_dot(
            &self.assistant.conn_state,
            self.game.account.signed_in(),
            self.game.account.checking() || self.game.account.active_id().is_some(),
        )
    }

    /// Measured width of [`Self::assistant_top_button`].
    pub fn assistant_top_button_width(&self, ui: &egui::Ui, compact: bool) -> f32 {
        if compact {
            return 24.0;
        }
        let galley = ui
            .painter()
            .layout_no_wrap("Assistant".into(), FontId::proportional(13.0), theme::text());
        galley.size().x + 28.0
    }

    /// Top-bar button beside File Sync & MCP.
    pub fn assistant_top_button(&mut self, ui: &mut egui::Ui, compact: bool) {
        let open = self.ui.panels_open.contains("AI Assistant");
        let (col, tip) = self.assistant_status_dot();
        let galley = (!compact).then(|| {
            ui.painter()
                .layout_no_wrap("Assistant".into(), FontId::proportional(13.0), theme::text())
        });
        let size = Vec2::new(
            galley.as_ref().map_or(24.0, |g| g.size().x + 28.0),
            24.0,
        );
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
        let icon_center = if compact {
            r.center()
        } else {
            Pos2::new(r.min.x + 12.0, r.center().y)
        };
        let icon_r = Rect::from_center_size(icon_center, Vec2::splat(14.0));
        let icon_col = if self.assistant.is_busy() {
            theme::select()
        } else if open {
            text_bright()
        } else {
            theme::text()
        };
        ti::paint(ui.painter(), icon_r, "sparkles", icon_col);
        if self.assistant.is_busy() || matches!(self.assistant.conn_state, ConnState::Error(_)) {
            let dot_pos = if compact {
                Pos2::new(r.max.x - 5.0, r.min.y + 5.0)
            } else {
                Pos2::new(r.min.x + 18.0, r.min.y + 6.0)
            };
            ui.painter().circle_filled(dot_pos, 2.5, col);
        }
        if let Some(galley) = galley {
            ui.painter().galley(
                Pos2::new(r.min.x + 22.0, r.center().y - galley.size().y / 2.0),
                galley,
                theme::text(),
            );
        }
        self.ui_rects.insert("assistant.button", r);
        if resp
            .on_hover_text(format!("AI Assistant (Ctrl+J): {tip}"))
            .clicked()
        {
            self.ui.panel_requests.push((Tab::Assistant, None));
        }
    }

    /// Main dockable AI Assistant panel UI.
    pub fn assistant_ui(&mut self, ui: &mut egui::Ui) {
        let panel_rect = ui.available_rect_before_wrap();
        ui.set_max_width(panel_rect.width().max(80.0));
        ui.painter().rect_filled(panel_rect, 0.0, canvas_bg());

        let mut send_prompt: Option<String> = None;
        let mut tool_decision: Option<(usize, usize, bool, bool)> = None;
        let mut submit_questions = false;
        let mut switch_to_agent_and_implement = false;

        // When the panel height is very tight (e.g. mobile soft keyboard open in
        // landscape), hide redundant header/plan/footer chrome so the composer
        // stays inside the clip rect and egui/eframe never drops IME focus.
        let ime_open = crate::android_bridge::ime_height_for(ui.ctx()) > 40.0;
        let compact_ime = !self.assistant.settings_open
            && (panel_rect.height() < 240.0 || (ime_open && panel_rect.height() < 320.0));

        // ── 1. Clean full-width single-row header ────────────────────────────
        if !compact_ime {
            self.assistant_header_ui(ui);
        }

        // ── Inline Models & API keys settings view ───────────────────────────
        if self.assistant.settings_open {
            self.assistant_settings_ui(ui);
            return;
        }

        // ── Signed-out state (only blocks when no Roblox session AND no BYOK key) ─
        if !self.assistant.byok.provider.is_byok() && self.game.account.active_id().is_none() {
            if let Some(first_prov) = [
                AssistantProvider::Anthropic,
                AssistantProvider::OpenAI,
                AssistantProvider::Gemini,
            ]
            .into_iter()
            .find(|&p| self.assistant.byok.has_credentials_for(p))
            {
                self.assistant.byok.provider = first_prov;
                self.assistant.byok.save();
            } else {
                ui.add_space(36.0);
                ui.vertical_centered(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                    ui.painter()
                        .circle_filled(ir.center(), 17.0, pill_bg());
                    ti::paint(ui.painter(), ir.shrink(8.0), "sparkles", text_bright());
                    ui.add_space(10.0);
                    ui.label(RichText::new("AI Assistant").size(15.0).strong().color(text_bright()));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Sign in to Roblox to use Studio Assistant, or bring your own API key (Anthropic, OpenAI, Gemini) with full MCP access.")
                            .size(12.0)
                            .color(text_muted()),
                    );
                    ui.add_space(14.0);
                    if pill_button(ui, "Sign in to Roblox", theme::accent(), theme::text_on(theme::accent())).clicked() {
                        self.game.account.open = true;
                    }
                    ui.add_space(8.0);
                    if pill_button(ui, "Use your own API key", pill_bg(), text_bright()).clicked() {
                        self.assistant.settings_open = true;
                    }
                });
                return;
            }
        }

        // ── 2. Optional error banner (human-readable) ────────────────────────
        if let Some(raw_err) = self.assistant.last_error.clone() {
            let clean = friendly_error_text(&raw_err);
            let can_retry = !self.assistant.is_busy()
                && self
                    .assistant
                    .active_thread()
                    .is_some_and(|t| !t.messages.is_empty());
            let mut dismiss = false;
            let mut do_retry = false;
            Frame::new()
                .inner_margin(Margin {
                    left: 12,
                    right: 12,
                    top: 8,
                    bottom: 0,
                })
                .show(ui, |ui| {
                    Frame::new()
                        .fill(Color32::from_rgb(56, 26, 30))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(112, 48, 54)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width((ui.available_width()).max(80.0));
                            ui.horizontal(|ui| {
                                let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                ti::paint(ui.painter(), ir, "alert-circle", theme::error());
                                ui.add_space(4.0);
                                let controls_w = if can_retry { 78.0 } else { 26.0 };
                                ui.vertical(|ui| {
                                    ui.set_width((ui.available_width() - controls_w).max(60.0));
                                    ui.label(
                                        RichText::new(&clean)
                                            .size(12.0)
                                            .color(Color32::from_rgb(248, 186, 186)),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                    if icon_btn(ui, "x", 13.0, 20.0, text_muted(), "Dismiss").clicked() {
                                        dismiss = true;
                                    }
                                    if can_retry {
                                        if pill_button(
                                            ui,
                                            "Retry",
                                            Color32::from_rgb(84, 38, 44),
                                            Color32::from_rgb(252, 212, 212),
                                        )
                                        .on_hover_text("Retry the last assistant turn")
                                        .clicked()
                                        {
                                            do_retry = true;
                                        }
                                    }
                                });
                            });
                        });
                });
            if do_retry {
                self.assistant_retry_last_turn();
            } else if dismiss {
                self.assistant.last_error = None;
            }
        }

        // ── 3. Optional active Plan card ─────────────────────────────────────
        // Hide the pinned Plan card when vertical space is tight (e.g. landscape
        // mobile keyboard open) so a long checklist never pushes the composer
        // off-screen, and auto-collapse its body while the soft keyboard is up.
        let plan_opt = (!compact_ime)
            .then(|| self.assistant.active_thread().and_then(|t| t.plan.clone()))
            .flatten();
        if let Some(plan) = plan_opt {
            let show_plan_body =
                self.assistant.plan_expanded && !ime_open && ui.available_height() >= 280.0;
            let can_implement = plan.finalized
                && self.assistant.mode == AssistantMode::Plan
                && !self.assistant.is_busy();
            let max_body_h = (panel_rect.height() * 0.36).clamp(72.0, 200.0);
            if render_plan_card(
                ui,
                &plan,
                panel_rect.width(),
                max_body_h,
                &mut self.assistant.plan_expanded,
                show_plan_body,
                can_implement,
            ) {
                switch_to_agent_and_implement = true;
            }
        }

        // ── 4. Compute exact transcript vs composer heights ──────────────────
        // Keep composer height strictly independent of selection/context state so
        // selecting parts or updating context never shifts the layout.
        // Never force a positive minimum transcript height when vertical space
        // is tight (e.g. mobile soft keyboard open): pushing the composer below
        // the drawer's clip rect causes egui::TextEdit to skip `o.ime`, which
        // immediately blurs the hidden input and dismisses the mobile keyboard.
        // Also bound the composer input with a vertical ScrollArea matching the
        // reserved height so wrapped or multi-line drafts can never push the
        // bottom action row (Send / Stop, Agent, model picker) below the clip edge.
        let max_lines = if compact_ime { 2 } else { 5 };
        let input_font = FontId::proportional(13.0);
        let row_h = ui.fonts_mut(|f| f.row_height(&input_font))
            + ui.spacing().extra_text_line_spacing;
        let item_spacing_y = ui.spacing().item_spacing.y;
        let outer_pad_h = if compact_ime { 4.0 } else { 12.0 };
        let card_pad_h = if compact_ime { 12.0 } else { 18.0 };
        let card_chrome_h = card_pad_h + item_spacing_y * 2.0 + 6.0 + 28.0 + 2.0;
        let hide_footer_caption = compact_ime || ime_open;
        let has_footer_caption =
            !hide_footer_caption && self.assistant_footer_caption().is_some();
        let caption_h = if has_footer_caption { 22.0 } else { 0.0 };
        let non_input_footer_h = item_spacing_y + outer_pad_h + card_chrome_h + caption_h;
        let avail_h = ui.available_height();
        let max_input_h = ((max_lines as f32) * row_h)
            .min((avail_h - non_input_footer_h).max(row_h));
        let input_wrap_w = (panel_rect.width() - if compact_ime { 34.0 } else { 46.0 }).max(80.0);
        let composer_input_h = estimate_composer_input_height(
            ui,
            &self.assistant.input,
            input_font,
            input_wrap_w,
            row_h,
            max_input_h,
        );
        let footer_h = non_input_footer_h + composer_input_h;
        let transcript_h = (avail_h - footer_h).max(0.0);

        let is_empty = self
            .assistant
            .active_thread()
            .map(|t| t.messages.is_empty())
            .unwrap_or(true);

        // ── 5. Scrollable message canvas ─────────────────────────────────────
        if transcript_h >= 24.0 {
        egui::ScrollArea::vertical()
            .id_salt(("assistant_transcript_scroll", &self.assistant.active_thread_id))
            .min_scrolled_height(transcript_h)
            .max_height(transcript_h)
            .auto_shrink([false, false])
            .stick_to_bottom(!is_empty)
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin {
                        left: 16,
                        right: 16,
                        top: 12,
                        bottom: 4,
                    })
                    .show(ui, |ui| {
                        let content_w = ui.available_width().max(120.0);
                        ui.set_width(content_w);

                        if is_empty {
                            ui.label(
                                RichText::new("Hi there! What can I help you build?")
                                    .size(13.5)
                                    .color(theme::text()),
                            );
                            ui.add_space(16.0);
                            for (icon, label, prompt) in [
                                (
                                    "search",
                                    "Inspect this place",
                                    "Inspect the current place hierarchy and summarize its scripts and structure.",
                                ),
                                (
                                    "code",
                                    "Explain what I have selected",
                                    "Inspect what I currently have selected and explain how it works.",
                                ),
                                (
                                    "sparkles",
                                    "Create a coin pickup system",
                                    "Create a spinning golden coin in Workspace with a ServerScript that awards Points on a player leaderstats when touched.",
                                ),
                                (
                                    "terminal",
                                    "Check Output for errors",
                                    "Check the console output for any warnings or errors and help me fix them.",
                                ),
                            ] {
                                if starter_chip(ui, icon, label).clicked() {
                                    send_prompt = Some(prompt.to_string());
                                }
                                ui.add_space(6.0);
                            }
                        } else {
                            let active_id = self.assistant.active_thread_id.clone();
                            ui.ctx().data_mut(|d| {
                                d.remove::<Rect>(egui::Id::new(ASSISTANT_SELECT_RECT_KEY));
                            });
                            let active_select_key = ui
                                .ctx()
                                .data(|d| d.get_temp::<String>(egui::Id::new(ASSISTANT_SELECT_MSG_KEY)));
                            let streaming_msg_idx = self
                                .assistant
                                .stream
                                .as_ref()
                                .filter(|s| s.thread_id == active_id)
                                .map(|s| s.msg_index);

                            if let Some(thread) =
                                self.assistant.threads.iter_mut().find(|t| t.id == active_id)
                            {
                                let segments =
                                    build_transcript_segments(&thread.id, &thread.messages, streaming_msg_idx);
                                let expanded_groups = &mut self.assistant.expanded_activity_groups;

                                for (si, seg) in segments.iter().enumerate() {
                                    let is_last = si + 1 == segments.len();
                                    let next_is_activity = matches!(
                                        segments.get(si + 1),
                                        Some(TranscriptSegment::ActivityGroup { .. })
                                    );
                                    match seg {
                                        TranscriptSegment::User { msg_idx } => {
                                            let msg_key = format!("u:{}:{}", thread.id, msg_idx);
                                            let msg_text = &thread.messages[*msg_idx].text;
                                            if active_select_key.as_deref() == Some(msg_key.as_str()) {
                                                render_selectable_message_box(ui, &msg_key, msg_text);
                                            } else {
                                                render_user_bubble(ui, msg_text, content_w);
                                                render_message_actions(ui, &msg_key, msg_text, true);
                                            }
                                            if !is_last {
                                                ui.add_space(10.0);
                                            }
                                        }
                                        TranscriptSegment::AssistantText { msg_idx } => {
                                            let msg_key = format!("a:{}:{}", thread.id, msg_idx);
                                            let msg_text = &thread.messages[*msg_idx].text;
                                            if active_select_key.as_deref() == Some(msg_key.as_str()) {
                                                render_selectable_message_box(ui, &msg_key, msg_text);
                                            } else {
                                                render_markdown(ui, msg_text);
                                                if streaming_msg_idx != Some(*msg_idx) {
                                                    render_message_actions(ui, &msg_key, msg_text, false);
                                                }
                                            }
                                            if !is_last {
                                                ui.add_space(if next_is_activity { 8.0 } else { 12.0 });
                                            }
                                        }
                                        TranscriptSegment::AssistantWaiting => {
                                            ui.horizontal(|ui| {
                                                ui.spinner();
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new("Thinking…")
                                                        .size(12.5)
                                                        .color(text_muted()),
                                                );
                                            });
                                            if !is_last {
                                                ui.add_space(12.0);
                                            }
                                        }
                                        TranscriptSegment::ActivityGroup {
                                            key,
                                            steps,
                                            trailing_wait,
                                        } => {
                                            if let Some(dec) = render_activity_group(
                                                ui,
                                                key,
                                                steps,
                                                *trailing_wait,
                                                &mut thread.messages,
                                                expanded_groups,
                                            ) {
                                                tool_decision = Some(dec);
                                            }
                                            if !is_last {
                                                ui.add_space(10.0);
                                            }
                                        }
                                    }
                                }
                            }

                            // Interactive Ask Questions card
                            if let Some(active) = &mut self.assistant.active_tool {
                                if let ActiveToolKind::Questions { questions } = &mut active.kind {
                                    ui.add_space(10.0);
                                    Frame::new()
                                        .fill(composer_bg())
                                        .corner_radius(CornerRadius::same(10))
                                        .stroke(Stroke::new(1.0, composer_border_focus()))
                                        .inner_margin(Margin::same(12))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width().max(80.0));
                                            ui.label(
                                                RichText::new("Assistant has a question")
                                                    .strong()
                                                    .size(12.5)
                                                    .color(text_bright()),
                                            );
                                            for q in questions.iter_mut() {
                                                ui.add_space(6.0);
                                                ui.label(
                                                    RichText::new(&q.question)
                                                        .size(12.5)
                                                        .color(theme::text()),
                                                );
                                                if !q.options.is_empty() {
                                                    ui.add_space(4.0);
                                                    ui.horizontal_wrapped(|ui| {
                                                        for opt in &q.options {
                                                            let sel = q.answer == opt.label;
                                                            let bg = if sel {
                                                                theme::accent()
                                                            } else {
                                                                pill_bg()
                                                            };
                                                            let fg = if sel {
                                                                theme::text_on(bg)
                                                            } else {
                                                                theme::text()
                                                            };
                                                            if pill_button(ui, &opt.label, bg, fg)
                                                                .clicked()
                                                            {
                                                                q.answer = opt.label.clone();
                                                            }
                                                        }
                                                    });
                                                }
                                                ui.add_space(4.0);
                                                let q_resp = ui.add(
                                                    egui::TextEdit::singleline(&mut q.answer)
                                                        .desired_width(f32::INFINITY)
                                                        .hint_text("Type an answer…"),
                                                );
                                                assistant_text_edit_long_press_menu(
                                                    ui,
                                                    &q_resp,
                                                    &mut q.answer,
                                                    true,
                                                    false,
                                                );
                                            }
                                            ui.add_space(8.0);
                                            if pill_button(
                                                ui,
                                                "Submit",
                                                theme::accent(),
                                                theme::text_on(theme::accent()),
                                            )
                                            .clicked()
                                            {
                                                submit_questions = true;
                                            }
                                        });
                                }
                            }
                        }
                        if let Some(retry) = &self.assistant.pending_retry {
                            if retry.thread_id == self.assistant.active_thread_id {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(format!(
                                            "Upstream hiccup ({}) — retrying ({}/{})…",
                                            retry.reason,
                                            retry.attempt,
                                            super::MAX_TRANSIENT_RETRIES,
                                        ))
                                        .size(12.0)
                                        .color(theme::warn()),
                                    );
                                });
                            }
                        }
                        // Reserve clearance only when a floating selection chip sits on the
                        // left above the composer so Copy/Select stays clickable above it.
                        if !compact_ime && !self.game.doc.selection.is_empty() {
                            ui.add_space(20.0);
                        }
                    });
                if self.assistant.scroll_to_bottom {
                    ui.scroll_to_cursor(Some(Align::BOTTOM));
                    self.assistant.scroll_to_bottom = false;
                }
            });
        }

        // ── 6. Unified rounded bottom composer (Studio-style) ────────────────
        self.assistant_composer_ui(ui, panel_rect.width(), compact_ime, composer_input_h, &mut send_prompt);

        // Apply deferred actions cleanly outside borrows
        if let Some((mi, ti, allow, always)) = tool_decision {
            self.assistant_decide_tool(mi, ti, allow, always);
        }
        if submit_questions {
            self.assistant_submit_questions();
        }
        if switch_to_agent_and_implement {
            self.assistant.mode = AssistantMode::Agent;
            if let Some(t) = self.assistant.active_thread_mut() {
                t.mode = AssistantMode::Agent;
            }
            send_prompt = Some("Implement the finalized plan step by step.".into());
        }
        if let Some(prompt) = send_prompt {
            if self.assistant.worker.is_none() {
                if let Some(uid) = self.game.account.active_id() {
                    self.assistant_start_worker(uid, ui.ctx().clone());
                }
            }
            self.assistant_send_user_message(prompt);
        }
    }

    fn assistant_header_ui(&mut self, ui: &mut egui::Ui) {
        let full_w = ui.available_width();
        let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(full_w, 40.0), Sense::hover());
        ui.painter().line_segment(
            [
                Pos2::new(bar_rect.min.x, bar_rect.max.y),
                Pos2::new(bar_rect.max.x, bar_rect.max.y),
            ],
            Stroke::new(1.0, border_subtle()),
        );

        let inner = bar_rect.shrink2(Vec2::new(12.0, 0.0));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let active_title = self
            .assistant
            .active_thread()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| "New chat".into());

        // Left: "New chat ▾" thread picker button
        let title_display = truncate_label(&active_title, 26);
        let title_galley = child.painter().layout_no_wrap(
            title_display,
            FontId::proportional(13.5),
            text_bright(),
        );
        let btn_w = (title_galley.size().x + 28.0).min((inner.width() - 90.0).max(90.0));
        let (tr, tresp) = child.allocate_exact_size(Vec2::new(btn_w, 28.0), Sense::click());
        if tresp.hovered() {
            child.painter().rect_filled(tr, 6.0, pill_bg());
        }
        child.painter().galley(
            Pos2::new(tr.min.x + 6.0, tr.center().y - title_galley.size().y / 2.0),
            title_galley,
            text_bright(),
        );
        let chev_r = Rect::from_center_size(
            Pos2::new(tr.max.x - 11.0, tr.center().y + 0.5),
            Vec2::splat(13.0),
        );
        ti::paint(child.painter(), chev_r, "chevron-down", text_muted());

        let threads_meta: Vec<(String, String, usize)> = self
            .assistant
            .threads
            .iter()
            .map(|t| (t.id.clone(), t.title.clone(), t.messages.len()))
            .collect();
        let mut pick_thread: Option<String> = None;
        let mut delete_thread: Option<String> = None;
        let mut create_new = false;

        egui::Popup::menu(&tresp)
            .width(236.0)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                const W: f32 = 220.0;
                ui.set_width(W);
                if menu_row_btn(ui, W, "plus", "New chat", false) {
                    create_new = true;
                    ui.close();
                }
                if !threads_meta.is_empty() {
                    ui.separator();
                }
                for (id, title, msg_cnt) in &threads_meta {
                    let selected = *id == self.assistant.active_thread_id;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let label = if *msg_cnt > 0 {
                            truncate_label(title, 22)
                        } else {
                            "New chat".into()
                        };
                        let (r, resp) = ui.allocate_exact_size(Vec2::new(W - 26.0, 26.0), Sense::click());
                        if selected || resp.hovered() {
                            ui.painter().rect_filled(
                                r,
                                5.0,
                                if selected { pill_bg() } else { theme::hover_bg() },
                            );
                        }
                        let g = ui.painter().layout_no_wrap(
                            label,
                            FontId::proportional(12.5),
                            if selected { text_bright() } else { theme::text() },
                        );
                        ui.painter().galley(
                            Pos2::new(r.min.x + 8.0, r.center().y - g.size().y / 2.0),
                            g,
                            theme::text(),
                        );
                        if resp.clicked() {
                            pick_thread = Some(id.clone());
                            ui.close();
                        }
                        if icon_btn(ui, "trash", 13.0, 22.0, text_faint(), "Delete chat").clicked() {
                            delete_thread = Some(id.clone());
                        }
                    });
                }
            });

        // Right: subtle status dot + New Chat icon + Overflow (⋯) icon
        let mut open_settings_delete = false;
        let mut open_byok_settings = false;
        let mut toggle_auto: Option<bool> = None;
        child.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Overflow menu button (⋯)
            let more_resp = icon_btn(ui, "dots", 16.0, 26.0, text_muted(), "Assistant options");
            if more_resp.clicked() {
                self.assistant.refresh_quota();
            }
            let (dot_col, dot_tip) = self.assistant_status_dot();
            let quota_clone = self.assistant.quota.clone();
            let auto_now = self.assistant.auto_approve;

            egui::Popup::menu(&more_resp)
                .width(248.0)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    const W: f32 = 232.0;
                    ui.set_width(W);
                    // Connection row
                    ui.horizontal(|ui| {
                        let (dr, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().circle_filled(dr.center(), 3.5, dot_col);
                        ui.label(RichText::new(&dot_tip).size(12.0).color(theme::text()));
                    });

                    // Quota section (product=2: Studio Assistant)
                    if let Some(q) = &quota_clone {
                        ui.add_space(6.0);
                        let used_frac = q.used_fraction();
                        let pct_used = q.percent_used();
                        let period_lbl = if q.free_trial_reset_period.contains("WEEKLY") {
                            "Weekly usage"
                        } else {
                            "Daily usage"
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(period_lbl).size(11.5).color(text_muted()));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{pct_used}% used"))
                                        .size(11.5)
                                        .color(text_bright()),
                                );
                            });
                        });
                        let (bar_r, _) =
                            ui.allocate_exact_size(Vec2::new(W, 4.0), Sense::hover());
                        ui.painter().rect_filled(bar_r, 2.0, pill_bg());
                        let fill_w = bar_r.width() * used_frac;
                        if fill_w > 0.0 {
                            let fill_col = if !q.allowed || used_frac >= 0.99 {
                                theme::error()
                            } else if used_frac >= 0.85 {
                                theme::warn()
                            } else {
                                theme::accent()
                            };
                            ui.painter().rect_filled(
                                Rect::from_min_size(bar_r.min, Vec2::new(fill_w, bar_r.height())),
                                2.0,
                                fill_col,
                            );
                        }
                        ui.add_space(3.0);
                        let reset_str = format_reset_countdown(&q.next_reset_eligible_time);
                        let sub_line = if q.free_trial_daily_allowance > 0 {
                            if let Some(r) = reset_str {
                                format!(
                                    "{} / {} left · {r}",
                                    q.free_trial_remaining, q.free_trial_daily_allowance
                                )
                            } else {
                                format!(
                                    "{} / {} left",
                                    q.free_trial_remaining, q.free_trial_daily_allowance
                                )
                            }
                        } else {
                            reset_str.unwrap_or_default()
                        };
                        if !sub_line.is_empty() {
                            ui.label(RichText::new(sub_line).size(10.5).color(text_faint()));
                        }
                        if q.subscription_credit_allowance > 0 {
                            ui.label(
                                RichText::new(format!(
                                    "Subscription: {} / {} left",
                                    q.subscription_credit_remaining, q.subscription_credit_allowance
                                ))
                                .size(10.5)
                                .color(text_faint()),
                            );
                        }
                        if q.limit_settings.additional_usage_enabled {
                            ui.label(
                                RichText::new(format!(
                                    "Robux spent today: R$ {} / {} (bal R$ {})",
                                    q.robux_spent_today,
                                    q.limit_settings.daily_limit,
                                    q.robux_balance
                                ))
                                .size(10.5)
                                .color(text_faint()),
                            );
                        }
                    }

                    ui.separator();
                    if menu_row_btn(ui, W, "adjustments-horizontal", "API keys…", false) {
                        open_byok_settings = true;
                        ui.close();
                    }
                    let mut auto = auto_now;
                    if ui
                        .checkbox(
                            &mut auto,
                            RichText::new("Auto-approve edits & tools").size(12.0),
                        )
                        .changed()
                    {
                        toggle_auto = Some(auto);
                    }
                    ui.separator();
                    if menu_row_btn(ui, W, "trash", "Delete current chat", true) {
                        open_settings_delete = true;
                        ui.close();
                    }
                });

            ui.add_space(2.0);
            if icon_btn(ui, "edit", 15.0, 26.0, text_muted(), "New chat").clicked() {
                create_new = true;
            }
        });

        if create_new {
            self.assistant.settings_open = false;
            self.assistant.new_thread();
        }
        if let Some(id) = pick_thread {
            self.assistant.settings_open = false;
            self.assistant.select_thread(&id);
        }
        if let Some(id) = delete_thread {
            self.assistant.delete_thread(&id);
        }
        if open_byok_settings {
            self.assistant.settings_open = !self.assistant.settings_open;
        }
        if let Some(auto) = toggle_auto {
            self.assistant.auto_approve = auto;
            self.assistant.save_store();
        }
        if open_settings_delete {
            self.assistant.delete_active_thread();
        }
    }

    fn assistant_settings_ui(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        let mut refresh_now = false;
        let mut switched_prov: Option<AssistantProvider> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        let w = ui.available_width().max(180.0);
                        ui.set_width(w);

                        // Sub-header with Back button
                        ui.horizontal(|ui| {
                            if pill_button(ui, "← Back", pill_bg(), text_bright()).clicked() {
                                self.assistant.settings_open = false;
                            }
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("API keys")
                                    .size(13.5)
                                    .strong()
                                    .color(text_bright()),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if icon_btn(ui, "refresh", 14.0, 24.0, text_muted(), "Refresh models from API keys").clicked() {
                                    refresh_now = true;
                                }
                            });
                        });
                        ui.add_space(12.0);

                        for prov in [
                            AssistantProvider::Anthropic,
                            AssistantProvider::OpenAI,
                            AssistantProvider::Gemini,
                        ] {
                            let env_present = self.assistant.byok.has_env_key(prov);
                            let is_loading = self.assistant.models_loading.contains(&prov);
                            let model_cnt = self.assistant.models.get(&prov).map(|v| v.len());
                            let err_msg = self.assistant.models_error.get(&prov).cloned();
                            let has_creds = self.assistant.byok.has_credentials_for(prov);

                            Frame::new()
                                .fill(composer_bg())
                                .corner_radius(CornerRadius::same(8))
                                .stroke(Stroke::new(1.0, border_subtle()))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    let inner_w = ui.available_width().max(120.0);
                                    ui.set_width(inner_w);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(prov.display_name())
                                                .size(12.5)
                                                .strong()
                                                .color(text_bright()),
                                        );
                                        if env_present {
                                            ui.label(
                                                RichText::new(format!(
                                                    "({})",
                                                    prov.env_var().unwrap_or("")
                                                ))
                                                .size(10.5)
                                                .color(text_muted()),
                                            );
                                        }
                                    });
                                    ui.add_space(5.0);

                                    let key_ref = match prov {
                                        AssistantProvider::Anthropic => {
                                            &mut self.assistant.byok.anthropic_api_key
                                        }
                                        AssistantProvider::OpenAI => {
                                            &mut self.assistant.byok.openai_api_key
                                        }
                                        AssistantProvider::Gemini => {
                                            &mut self.assistant.byok.gemini_api_key
                                        }
                                        AssistantProvider::Roblox => unreachable!(),
                                    };
                                    let hint = match prov {
                                        AssistantProvider::Anthropic => "sk-ant-…",
                                        AssistantProvider::OpenAI => "sk-…",
                                        AssistantProvider::Gemini => "AIza…",
                                        AssistantProvider::Roblox => "",
                                    };
                                    let key_resp = ui.add_sized(
                                        Vec2::new(inner_w, 26.0),
                                        egui::TextEdit::singleline(key_ref)
                                            .password(true)
                                            .hint_text(hint),
                                    );
                                    let key_edited = assistant_text_edit_long_press_menu(
                                        ui, &key_resp, key_ref, true, true,
                                    );
                                    if key_resp.changed() || key_edited {
                                        changed = true;
                                        if self.assistant.byok.provider == AssistantProvider::Roblox
                                            && self.game.account.active_id().is_none()
                                        {
                                            switched_prov = Some(prov);
                                        }
                                    }

                                    if prov == AssistantProvider::OpenAI {
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(
                                                "Base URL (OpenAI, OpenRouter, Ollama, …)",
                                            )
                                            .size(10.5)
                                            .color(text_muted()),
                                        );
                                        ui.add_space(3.0);
                                        let url_resp = ui.add_sized(
                                            Vec2::new(inner_w, 24.0),
                                            egui::TextEdit::singleline(
                                                &mut self.assistant.byok.openai_base_url,
                                            )
                                            .hint_text("https://api.openai.com/v1"),
                                        );
                                        let url_edited = assistant_text_edit_long_press_menu(
                                            ui,
                                            &url_resp,
                                            &mut self.assistant.byok.openai_base_url,
                                            true,
                                            false,
                                        );
                                        if url_resp.changed() || url_edited {
                                            changed = true;
                                        }
                                    }

                                    // Live model discovery status
                                    if is_loading {
                                        ui.add_space(5.0);
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(
                                                RichText::new("Fetching available models…")
                                                    .size(11.0)
                                                    .color(text_muted()),
                                            );
                                        });
                                    } else if let Some(err) = err_msg {
                                        ui.add_space(5.0);
                                        ui.label(
                                            RichText::new(truncate_label(&err, 120))
                                                .size(11.0)
                                                .color(theme::error()),
                                        );
                                    } else if let Some(cnt) = model_cnt {
                                        ui.add_space(5.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "{cnt} model{} available in chat picker",
                                                if cnt == 1 { "" } else { "s" }
                                            ))
                                            .size(11.0)
                                            .color(OK_GREEN),
                                        );
                                    } else if !has_creds {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new("Not configured")
                                                .size(10.5)
                                                .color(text_faint()),
                                        );
                                    }
                                });
                            ui.add_space(8.0);
                        }

                        ui.add_space(4.0);
                        let storage_note = if cfg!(target_arch = "wasm32") {
                            "Stored locally in your browser (localStorage). Requests go directly to the provider API."
                        } else {
                            "Stored locally in ~/.config/rustudio/assistant_byok.json (0600 permissions)."
                        };
                        ui.label(RichText::new(storage_note).size(10.5).color(text_faint()));
                    });
            });

        if let Some(p) = switched_prov {
            self.assistant.byok.provider = p;
        }
        if changed {
            self.assistant.mark_byok_keys_changed();
        }
        if refresh_now {
            self.assistant.refresh_all_configured_models(true);
        }
    }

    fn assistant_footer_caption(&self) -> Option<String> {
        if self.assistant.byok.provider.is_byok() {
            let prov_enum = self.assistant.byok.provider;
            let prov = prov_enum.label();
            let model = self.assistant.byok.active_model();
            if self.assistant.byok.is_byok_ready() {
                Some(format!("{prov} · {model}"))
            } else if self.assistant.byok.has_credentials_for(prov_enum) {
                if self.assistant.models_loading.contains(&prov_enum) {
                    Some(format!("{prov} · Loading available models…"))
                } else {
                    Some(format!("{prov} · Pick a model from the model selector"))
                }
            } else {
                Some(format!("{prov} selected — add your API key in API keys"))
            }
        } else {
            roblox_footer_caption(&self.assistant.conn_state)
        }
    }

    fn assistant_composer_ui(
        &mut self,
        ui: &mut egui::Ui,
        panel_w: f32,
        compact_ime: bool,
        input_max_h: f32,
        send_prompt: &mut Option<String>,
    ) {
        let busy = self.assistant.is_busy();
        let has_text = !self.assistant.input.trim().is_empty();
        let focus_id = ui.id().with("assistant_input_focused");
        let was_focused = ui.data(|d| d.get_temp::<bool>(focus_id).unwrap_or(false));

        let side_pad = if compact_ime { 6.0 } else { 12.0 };
        let outer_w = (panel_w - side_pad * 2.0).max(120.0);
        let card_inner_w = (outer_w - 22.0).max(80.0);

        let mut card_rect = Rect::NOTHING;
        Frame::new()
            .inner_margin(Margin {
                left: if compact_ime { 6 } else { 12 },
                right: if compact_ime { 6 } else { 12 },
                top: if compact_ime { 2 } else { 4 },
                bottom: if compact_ime { 2 } else { 8 },
            })
            .show(ui, |ui| {
                ui.set_width(outer_w);
                ui.set_max_width(outer_w);

                let border_col = if was_focused {
                    composer_border_focus()
                } else {
                    composer_border()
                };
                let card_resp = Frame::new()
                    .fill(composer_bg())
                    .corner_radius(CornerRadius::same(12))
                    .stroke(Stroke::new(1.0, border_col))
                    .inner_margin(Margin {
                        left: 12,
                        right: 10,
                        top: if compact_ime { 6 } else { 10 },
                        bottom: if compact_ime { 6 } else { 8 },
                    })
                    .show(ui, |ui| {
                        ui.set_width(card_inner_w);
                        ui.set_max_width(card_inner_w);

                        // Frameless multiline input with a stable explicit ID so
                        // layout changes above (mobile keyboard opening, banners,
                        // transcript collapse) never drop focus.
                        let composer_id = egui::Id::new(ASSISTANT_INPUT_ID);
                        let enter_submit = ui.memory(|m| m.has_focus(composer_id))
                            && ui.input_mut(|i| {
                                !i.modifiers.shift
                                    && !i.modifiers.ctrl
                                    && !i.modifiers.command
                                    && !i.modifiers.alt
                                    && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                            });
                        let mut input_clip = ui.clip_rect();
                        let input_resp = egui::ScrollArea::vertical()
                            .id_salt("assistant_composer_input_scroll")
                            .max_height(input_max_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                input_clip = ui.clip_rect();
                                ui.add(
                                    egui::TextEdit::multiline(&mut self.assistant.input)
                                        .id(composer_id)
                                        .frame(Frame::NONE)
                                        .font(FontId::proportional(13.0))
                                        .text_color(text_bright())
                                        .desired_width(f32::INFINITY)
                                        .desired_rows(1)
                                        .hint_text(
                                            RichText::new("Ask Assistant").color(text_faint()).size(13.0),
                                        ),
                                )
                            })
                            .inner;
                        assistant_text_edit_long_press_menu(
                            ui,
                            &input_resp,
                            &mut self.assistant.input,
                            false,
                            false,
                        );
                        let focused = input_resp.has_focus();
                        let visible_input_rect = input_resp.rect.intersect(input_clip);
                        ui.ctx().data_mut(|d| {
                            if focused && visible_input_rect.is_positive() {
                                d.insert_temp(
                                    egui::Id::new(ASSISTANT_INPUT_RECT_KEY),
                                    visible_input_rect,
                                );
                            } else {
                                d.remove::<Rect>(egui::Id::new(ASSISTANT_INPUT_RECT_KEY));
                            }
                        });
                        if input_resp.gained_focus() || input_resp.clicked() {
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(
                                    egui::Id::new(ASSISTANT_FOCUS_FRAME_KEY),
                                    self.game.frame_no,
                                );
                            });
                        }
                        if focused {
                            ensure_assistant_ime_output(ui.ctx(), input_resp.rect, input_clip);
                        }
                        ui.data_mut(|d| d.insert_temp(focus_id, focused));

                        let enter_pressed = enter_submit
                            || (focused
                                && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift));
                        if enter_pressed {
                            if self.assistant.input.ends_with('\n') {
                                self.assistant.input.pop();
                            }
                            if !busy && !self.assistant.input.trim().is_empty() {
                                *send_prompt = Some(std::mem::take(&mut self.assistant.input));
                            }
                        }

                        ui.add_space(6.0);

                        // Bottom action bar inside the composer card
                        ui.horizontal(|ui| {
                            // Left: "+" quick-context menu & sliders auto-approve toggle
                            let plus_resp =
                                icon_circle_btn(ui, "plus", 14.0, 26.0, pill_bg(), theme::text(), "Quick actions");
                            egui::Popup::menu(&plus_resp)
                                .width(220.0)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                                .show(|ui| {
                                    const W: f32 = 204.0;
                                    ui.set_width(W);
                                    if menu_row_btn(ui, W, "photo", "Capture & analyze viewport", false) {
                                        *send_prompt = Some("Take a screenshot of the current 3D viewport and describe what you see.".into());
                                    }
                                    if menu_row_btn(ui, W, "search", "Explore game hierarchy", false) {
                                        *send_prompt = Some("Search the game tree and give me an overview of the place.".into());
                                    }
                                    if menu_row_btn(ui, W, "terminal", "Check console output", false) {
                                        *send_prompt = Some("Check the console output for errors or warnings and explain how to fix them.".into());
                                    }
                                });

                            ui.add_space(2.0);
                            let auto_on = self.assistant.auto_approve;
                            let auto_bg = if auto_on {
                                Color32::from_rgb(35, 52, 92)
                            } else {
                                Color32::TRANSPARENT
                            };
                            let auto_fg = if auto_on { theme::select() } else { text_muted() };
                            if icon_circle_btn(
                                ui,
                                "adjustments-horizontal",
                                15.0,
                                26.0,
                                auto_bg,
                                auto_fg,
                                if auto_on {
                                    "Auto-approve edits & Luau: ON (click to ask before edits)"
                                } else {
                                    "Auto-approve edits & Luau: OFF (click to auto-approve)"
                                },
                            )
                            .clicked()
                            {
                                self.assistant.auto_approve = !self.assistant.auto_approve;
                                self.assistant.save_store();
                            }

                            // Right: model picker + "Agent ▾" pill + circular Send/Stop button
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                // Send / Stop circle button
                                if busy {
                                    if icon_circle_btn(
                                        ui,
                                        "square-filled",
                                        10.0,
                                        28.0,
                                        pill_hover(),
                                        text_bright(),
                                        "Stop generating",
                                    )
                                    .clicked()
                                    {
                                        self.assistant.cancel_active();
                                    }
                                } else {
                                    let (bg, fg) = if has_text {
                                        (text_bright(), canvas_bg())
                                    } else {
                                        (pill_bg(), text_faint())
                                    };
                                    let resp = icon_circle_btn(
                                        ui,
                                        "arrow-up",
                                        15.0,
                                        28.0,
                                        bg,
                                        fg,
                                        "Send (Enter)",
                                    );
                                    if resp.clicked() && has_text {
                                        *send_prompt = Some(std::mem::take(&mut self.assistant.input));
                                    }
                                }

                                ui.add_space(6.0);

                                // "Agent ▾" / "Plan ▾" pill dropdown
                                let mode_lbl = self.assistant.mode.label();
                                let mg = ui.painter().layout_no_wrap(
                                    mode_lbl.into(),
                                    FontId::proportional(12.0),
                                    theme::text(),
                                );
                                let (mr, mresp) = ui.allocate_exact_size(
                                    Vec2::new(mg.size().x + 28.0, 26.0),
                                    Sense::click(),
                                );
                                ui.painter().rect_filled(
                                    mr,
                                    13.0,
                                    if mresp.hovered() { pill_hover() } else { pill_bg() },
                                );
                                ui.painter().galley(
                                    Pos2::new(mr.min.x + 10.0, mr.center().y - mg.size().y / 2.0),
                                    mg,
                                    theme::text(),
                                );
                                let cr = Rect::from_center_size(
                                    Pos2::new(mr.max.x - 10.0, mr.center().y + 0.5),
                                    Vec2::splat(11.0),
                                );
                                ti::paint(ui.painter(), cr, "chevron-down", text_muted());

                                let mut picked_mode: Option<AssistantMode> = None;
                                egui::Popup::menu(&mresp)
                                    .width(206.0)
                                    .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
                                    .show(|ui| {
                                        const W: f32 = 190.0;
                                        ui.set_width(W);
                                        for (m, desc) in [
                                            (AssistantMode::Agent, "Inspect, edit scripts & run Luau"),
                                            (AssistantMode::Plan, "Read-only research & planning"),
                                        ] {
                                            let sel = self.assistant.mode == m;
                                            let (r, resp) = ui.allocate_exact_size(
                                                Vec2::new(W, 38.0),
                                                Sense::click(),
                                            );
                                            if sel || resp.hovered() {
                                                ui.painter().rect_filled(
                                                    r,
                                                    6.0,
                                                    if sel { pill_bg() } else { theme::hover_bg() },
                                                );
                                            }
                                            let g1 = ui.painter().layout_no_wrap(
                                                m.label().into(),
                                                FontId::proportional(12.5),
                                                text_bright(),
                                            );
                                            let g2 = ui.painter().layout_no_wrap(
                                                desc.into(),
                                                FontId::proportional(10.5),
                                                text_muted(),
                                            );
                                            ui.painter().galley(
                                                Pos2::new(r.min.x + 8.0, r.min.y + 4.0),
                                                g1,
                                                text_bright(),
                                            );
                                            ui.painter().galley(
                                                Pos2::new(r.min.x + 8.0, r.min.y + 20.0),
                                                g2,
                                                text_muted(),
                                            );
                                            if resp.clicked() {
                                                picked_mode = Some(m);
                                            }
                                        }
                                    });
                                if let Some(m) = picked_mode {
                                    self.assistant.mode = m;
                                    if let Some(t) = self.assistant.active_thread_mut() {
                                        t.mode = m;
                                    }
                                }

                                ui.add_space(6.0);

                                // Model picker pill dropdown ("Roblox ▾" or active BYOK model),
                                // clamped to the remaining horizontal space so it never overlaps
                                // the left action buttons on narrow panels.
                                let max_pill_w = (ui.available_width() - 4.0).max(52.0);
                                let pill_col = if self.assistant.byok.provider.is_byok() {
                                    text_bright()
                                } else {
                                    text_muted()
                                };
                                let raw_lbl = self.assistant.byok.short_pill_label();
                                let mut pg = ui.painter().layout_no_wrap(
                                    raw_lbl.clone(),
                                    FontId::proportional(11.5),
                                    pill_col,
                                );
                                if pg.size().x + 24.0 > max_pill_w {
                                    let max_text_w = (max_pill_w - 24.0).max(16.0);
                                    let chars: Vec<char> = raw_lbl.chars().collect();
                                    let mut trimmed = String::from("…");
                                    for n in (1..chars.len()).rev() {
                                        let cand = format!("{}…", chars[..n].iter().collect::<String>());
                                        let g = ui.painter().layout_no_wrap(
                                            cand.clone(),
                                            FontId::proportional(11.5),
                                            pill_col,
                                        );
                                        if g.size().x <= max_text_w {
                                            trimmed = cand;
                                            pg = g;
                                            break;
                                        }
                                    }
                                    if trimmed == "…" {
                                        pg = ui.painter().layout_no_wrap(
                                            trimmed,
                                            FontId::proportional(11.5),
                                            pill_col,
                                        );
                                    }
                                }
                                let pill_w = (pg.size().x + 24.0).min(max_pill_w);
                                let (pr, presp) = ui.allocate_exact_size(
                                    Vec2::new(pill_w, 26.0),
                                    Sense::click(),
                                );
                                ui.painter().rect_filled(
                                    pr,
                                    13.0,
                                    if presp.hovered() {
                                        pill_hover()
                                    } else if self.assistant.byok.provider.is_byok() {
                                        if theme::is_dark() {
                                            Color32::from_rgb(36, 46, 62)
                                        } else {
                                            Color32::from_rgb(219, 232, 248)
                                        }
                                    } else {
                                        pill_bg()
                                    },
                                );
                                ui.painter().galley(
                                    Pos2::new(pr.min.x + 9.0, pr.center().y - pg.size().y / 2.0),
                                    pg,
                                    theme::text(),
                                );
                                let pcr = Rect::from_center_size(
                                    Pos2::new(pr.max.x - 9.0, pr.center().y + 0.5),
                                    Vec2::splat(10.0),
                                );
                                ti::paint(ui.painter(), pcr, "chevron-down", text_muted());
                                if presp.clicked() {
                                    self.assistant.refresh_all_configured_models(false);
                                }

                                let mut pick_selection: Option<(AssistantProvider, String)> = None;
                                let mut refresh_models = false;
                                let mut open_cfg = false;
                                let cur_prov = self.assistant.byok.provider;
                                let cur_model = self.assistant.byok.active_model().to_string();
                                let signed_in_rbx = self.game.account.active_id().is_some();

                                egui::Popup::menu(&presp)
                                    .width(292.0)
                                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                    .show(|ui| {
                                        const W: f32 = 276.0;
                                        ui.set_width(W);

                                        // Search filter + refresh button
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                Vec2::new(W - 30.0, 24.0),
                                                egui::TextEdit::singleline(
                                                    &mut self.assistant.model_filter,
                                                )
                                                .id(egui::Id::new("assistant_model_filter"))
                                                .hint_text("Filter models…"),
                                            );
                                            if icon_btn(
                                                ui,
                                                "refresh",
                                                13.5,
                                                24.0,
                                                text_muted(),
                                                "Refresh available models",
                                            )
                                            .clicked()
                                            {
                                                refresh_models = true;
                                            }
                                        });
                                        ui.add_space(4.0);

                                        let filter_lc =
                                            self.assistant.model_filter.trim().to_ascii_lowercase();
                                        let mut close_menu = false;

                                        egui::ScrollArea::vertical()
                                            .max_height(300.0)
                                            .auto_shrink([false, true])
                                            .show(ui, |ui| {
                                                const ROW_W: f32 = W - 12.0;
                                                ui.set_width(ROW_W);

                                                // Official Roblox Assistant option
                                                if signed_in_rbx
                                                    && (filter_lc.is_empty()
                                                        || "roblox assistant auto"
                                                            .contains(&filter_lc))
                                                {
                                                    let sel = cur_prov == AssistantProvider::Roblox;
                                                    if model_picker_row(
                                                        ui,
                                                        ROW_W,
                                                        "Roblox Assistant",
                                                        Some("auto"),
                                                        sel,
                                                    ) {
                                                        pick_selection = Some((
                                                            AssistantProvider::Roblox,
                                                            "auto".into(),
                                                        ));
                                                        close_menu = true;
                                                    }
                                                }

                                                let mut any_byok = false;
                                                for prov in [
                                                    AssistantProvider::Anthropic,
                                                    AssistantProvider::OpenAI,
                                                    AssistantProvider::Gemini,
                                                ] {
                                                    if !self.assistant.byok.has_credentials_for(prov)
                                                    {
                                                        continue;
                                                    }
                                                    any_byok = true;
                                                    ui.add_space(6.0);
                                                    ui.label(
                                                        RichText::new(
                                                            prov.label().to_ascii_uppercase(),
                                                        )
                                                        .size(10.0)
                                                        .strong()
                                                        .color(text_faint()),
                                                    );
                                                    ui.add_space(2.0);

                                                    if self.assistant.models_loading.contains(&prov)
                                                    {
                                                        ui.horizontal(|ui| {
                                                            ui.spinner();
                                                            ui.label(
                                                                RichText::new("Loading models…")
                                                                    .size(11.5)
                                                                    .color(text_muted()),
                                                            );
                                                        });
                                                    } else if let Some(err) =
                                                        self.assistant.models_error.get(&prov)
                                                    {
                                                        ui.label(
                                                            RichText::new(truncate_label(err, 90))
                                                                .size(11.0)
                                                                .color(theme::error()),
                                                        );
                                                    } else if let Some(list) =
                                                        self.assistant.models.get(&prov)
                                                    {
                                                        let mut shown = 0usize;
                                                        for m in list {
                                                            if !filter_lc.is_empty()
                                                                && !m
                                                                    .id
                                                                    .to_ascii_lowercase()
                                                                    .contains(&filter_lc)
                                                                && !m
                                                                    .display_name
                                                                    .to_ascii_lowercase()
                                                                    .contains(&filter_lc)
                                                            {
                                                                continue;
                                                            }
                                                            let sel = cur_prov == prov
                                                                && cur_model == m.id;
                                                            let primary = if m.display_name != m.id
                                                            {
                                                                m.display_name.as_str()
                                                            } else {
                                                                m.id.as_str()
                                                            };
                                                            let sub = if m.display_name != m.id {
                                                                Some(m.id.as_str())
                                                            } else {
                                                                None
                                                            };
                                                            if model_picker_row(
                                                                ui, ROW_W, primary, sub, sel,
                                                            ) {
                                                                pick_selection =
                                                                    Some((prov, m.id.clone()));
                                                                close_menu = true;
                                                            }
                                                            shown += 1;
                                                        }
                                                        if shown == 0 {
                                                            ui.label(
                                                                RichText::new(if list.is_empty() {
                                                                    "No models returned by API key."
                                                                } else {
                                                                    "No matching models."
                                                                })
                                                                .size(11.0)
                                                                .color(text_faint()),
                                                            );
                                                        }
                                                    }
                                                }

                                                if !any_byok {
                                                    ui.add_space(6.0);
                                                    ui.label(
                                                        RichText::new(
                                                            "Add an Anthropic, OpenAI, or Gemini API key to list all models on your key with full MCP access.",
                                                        )
                                                        .size(11.0)
                                                        .color(text_faint()),
                                                    );
                                                }
                                            });

                                        ui.separator();
                                        if menu_row_btn(
                                            ui,
                                            W,
                                            "adjustments-horizontal",
                                            "API keys…",
                                            false,
                                        ) {
                                            open_cfg = true;
                                            close_menu = true;
                                        }
                                        if close_menu {
                                            ui.close();
                                        }
                                    });

                                if let Some((prov, model_id)) = pick_selection {
                                    self.assistant.byok.provider = prov;
                                    if prov.is_byok() {
                                        self.assistant.byok.set_model_for(prov, model_id);
                                    }
                                    self.assistant.byok.save();
                                    self.assistant.last_error = None;
                                }
                                if refresh_models {
                                    self.assistant.refresh_all_configured_models(true);
                                }
                                if open_cfg {
                                    self.assistant.settings_open = true;
                                }
                            });
                        });
                    });
                card_rect = card_resp.response.rect;

                // Optional status caption below composer (only for actionable status / BYOK info;
                // omits the redundant AI disclaimer banner to maximize chat space).
                let ime_open_footer =
                    crate::android_bridge::ime_height_for(ui.ctx()) > 40.0;
                if !compact_ime && !ime_open_footer {
                    if let Some(footer) = self.assistant_footer_caption() {
                        ui.add_space(4.0);
                        ui.vertical_centered(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(footer).size(10.5).color(text_faint()),
                                )
                                .truncate(),
                            );
                        });
                    }
                }
            });

        // Floating strip directly above the composer card (selection chip on the left,
        // context ring on the right). Drawn as a zero-layout-impact overlay so neither
        // selecting objects nor the context ring ever shifts the composer or transcript.
        if !compact_ime && card_rect.is_positive() && card_rect.width() >= 60.0 {
            let strip_h = 26.0;
            let strip_rect = Rect::from_min_max(
                Pos2::new(card_rect.min.x, card_rect.min.y - strip_h - 4.0),
                Pos2::new(card_rect.max.x, card_rect.min.y - 4.0),
            );
            let mut strip_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(strip_rect)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            strip_ui.set_clip_rect(ui.clip_rect());

            let ctx_snap = self.assistant_context_snapshot();
            let ring_reserve = 32.0;
            let max_chip_w = (strip_rect.width() - ring_reserve).max(40.0);

            if let Some(&first_sel) = self.game.doc.selection.first() {
                let sel_path = tree::path(&self.game.doc, first_sel);
                let extra = if self.game.doc.selection.len() > 1 {
                    format!(" +{}", self.game.doc.selection.len() - 1)
                } else {
                    String::new()
                };
                let max_chars = ((max_chip_w - 30.0) / 6.2).floor().clamp(8.0, 40.0) as usize;
                let label_text = format!("{}{extra}", truncate_label(&sel_path, max_chars));
                Frame::new()
                    .fill(composer_bg())
                    .corner_radius(CornerRadius::same(7))
                    .stroke(Stroke::new(1.0, composer_border()))
                    .inner_margin(Margin::symmetric(7, 3))
                    .show(&mut strip_ui, |ui| {
                        ui.set_max_width(max_chip_w);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::hover());
                            ti::paint(ui.painter(), ir, "cube", theme::select());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(label_text).size(11.0).color(theme::text()),
                                )
                                .truncate(),
                            );
                        });
                    });
            }

            let mut start_fresh_chat = false;
            strip_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ring_resp = render_context_ring_btn(ui, &ctx_snap);
                egui::Popup::menu(&ring_resp)
                    .width(248.0)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        const W: f32 = 232.0;
                        ui.set_width(W);
                        if render_context_popup_body(ui, W, &ctx_snap) {
                            start_fresh_chat = true;
                            ui.close();
                        }
                    });
            });
            if start_fresh_chat {
                self.assistant.new_thread();
            }
        }
    }
}

fn render_plan_card(
    ui: &mut egui::Ui,
    plan: &super::PlanState,
    panel_w: f32,
    max_body_h: f32,
    plan_expanded: &mut bool,
    show_plan_body: bool,
    can_implement: bool,
) -> bool {
    let mut implement_clicked = false;
    let card_outer_w = (panel_w - 24.0).max(80.0);
    let card_inner_w = (card_outer_w - 22.0).max(60.0);
    Frame::new()
        .inner_margin(Margin {
            left: 12,
            right: 12,
            top: 8,
            bottom: 4,
        })
        .show(ui, |ui| {
            ui.set_width(card_outer_w);
            ui.set_max_width(card_outer_w);
            Frame::new()
                .fill(composer_bg())
                .stroke(Stroke::new(1.0, border_subtle()))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(card_inner_w);
                    ui.set_max_width(card_inner_w);
                    let spacing_x = ui.spacing().item_spacing.x;
                    let done_cnt = plan.items.iter().filter(|i| i.done).count();
                    let total = plan.items.len();
                    let impl_reserve = if can_implement { 82.0 + spacing_x } else { 0.0 };
                    let title_w = (card_inner_w - 13.0 - spacing_x - impl_reserve).max(40.0);
                    ui.horizontal_top(|ui| {
                        ui.set_max_width(card_inner_w);
                        let chev = if show_plan_body {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        };
                        let title = if total > 0 {
                            format!("{}  ({done_cnt}/{total})", plan.title)
                        } else {
                            plan.title.clone()
                        };
                        let (ir, chev_resp) =
                            ui.allocate_exact_size(Vec2::new(13.0, 16.0), Sense::click());
                        ti::paint(
                            ui.painter(),
                            Rect::from_center_size(ir.center(), Vec2::splat(13.0)),
                            chev,
                            text_muted(),
                        );
                        let title_clicked = ui
                            .vertical(|ui| {
                                ui.set_width(title_w);
                                ui.set_max_width(title_w);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(title)
                                            .size(12.5)
                                            .strong()
                                            .color(text_bright()),
                                    )
                                    .wrap()
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            })
                            .inner;
                        if chev_resp.clicked() || title_clicked {
                            *plan_expanded = !*plan_expanded;
                        }
                        if can_implement {
                            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                if pill_button(
                                    ui,
                                    "Implement",
                                    theme::accent(),
                                    theme::text_on(theme::accent()),
                                )
                                .clicked()
                                {
                                    implement_clicked = true;
                                }
                            });
                        }
                    });
                    if show_plan_body {
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("assistant_plan_body_scroll")
                            .max_width(card_inner_w)
                            .max_height(max_body_h)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let body_w = ui.available_width().min(card_inner_w).max(56.0);
                                ui.set_width(body_w);
                                ui.set_max_width(body_w);
                                if !plan.summary.is_empty() {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&plan.summary)
                                                .size(12.0)
                                                .color(text_muted()),
                                        )
                                        .wrap(),
                                    );
                                }
                                if !plan.items.is_empty() {
                                    if !plan.summary.is_empty() {
                                        ui.add_space(4.0);
                                    }
                                    let item_text_w = (body_w - 13.0 - spacing_x).max(40.0);
                                    for item in &plan.items {
                                        ui.horizontal_top(|ui| {
                                            ui.set_max_width(body_w);
                                            let (ir, _) = ui.allocate_exact_size(
                                                Vec2::new(13.0, 16.0),
                                                Sense::hover(),
                                            );
                                            if item.done {
                                                ti::paint(
                                                    ui.painter(),
                                                    Rect::from_center_size(
                                                        ir.center(),
                                                        Vec2::splat(13.0),
                                                    ),
                                                    "check",
                                                    OK_GREEN,
                                                );
                                            } else {
                                                ui.painter().circle_stroke(
                                                    ir.center(),
                                                    4.0,
                                                    Stroke::new(1.1, text_faint()),
                                                );
                                            }
                                            let col = if item.done {
                                                text_muted()
                                            } else {
                                                theme::text()
                                            };
                                            ui.vertical(|ui| {
                                                ui.set_width(item_text_w);
                                                ui.set_max_width(item_text_w);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&item.text)
                                                            .size(12.0)
                                                            .color(col),
                                                    )
                                                    .wrap(),
                                                );
                                            });
                                        });
                                    }
                                }
                            });
                    }
                });
        });
    implement_clicked
}

/// Paints a crisp rotating arc strictly centered inside `rect`. Unlike
/// `ui.spinner()`, this never allocates `spacing.interact_size.y` or overflows
/// out of compact icon slots.
fn paint_compact_spinner(ui: &egui::Ui, rect: Rect, color: Color32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.request_repaint();
    let radius = (rect.width().min(rect.height()) * 0.5 - 1.25).max(2.5);
    let n_points = 20u32;
    let time = ui.input(|i| i.time);
    let start_angle = time * std::f64::consts::TAU;
    let span = 220f64.to_radians() + 60f64.to_radians() * (time * 1.6).sin();
    let end_angle = start_angle + span;
    let points: Vec<Pos2> = (0..=n_points)
        .map(|i| {
            let t = i as f64 / n_points as f64;
            let angle = start_angle + (end_angle - start_angle) * t;
            let (sin, cos) = angle.sin_cos();
            rect.center() + Vec2::new(cos as f32, sin as f32) * radius
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(1.6, color)));
}

/// Lays out a single-line galley truncated with `…` to fit within `max_w`.
fn layout_ellipsized_single_line(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let full = painter.layout_no_wrap(text.to_string(), font.clone(), color);
    if full.size().x <= max_w || max_w <= 12.0 {
        return full;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    let mut best = painter.layout_no_wrap("…".to_string(), font.clone(), color);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand = format!("{}…", chars[..mid].iter().collect::<String>());
        let g = painter.layout_no_wrap(cand, font.clone(), color);
        if g.size().x <= max_w {
            best = g;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    best
}

fn render_user_bubble(ui: &mut egui::Ui, text: &str, max_w: f32) {
    let bubble_max_w = (max_w * 0.84).max(120.0);
    let font = FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout(text.to_string(), font.clone(), text_bright(), bubble_max_w);
    let text_w = (galley.size().x.ceil() + 2.0).clamp(16.0, bubble_max_w);
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        Frame::new()
            .fill(user_bubble_bg())
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(text_w);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(text).font(font).color(text_bright())).wrap(),
                    );
                });
            });
    });
}

enum ActivityStep {
    Thinking {
        msg_idx: usize,
        actively_thinking: bool,
    },
    Tool {
        msg_idx: usize,
        tool_idx: usize,
    },
}

enum TranscriptSegment {
    User {
        msg_idx: usize,
    },
    AssistantText {
        msg_idx: usize,
    },
    AssistantWaiting,
    ActivityGroup {
        key: String,
        steps: Vec<ActivityStep>,
        trailing_wait: bool,
    },
}

fn build_transcript_segments(
    thread_id: &str,
    messages: &[super::ChatMessage],
    streaming_msg_idx: Option<usize>,
) -> Vec<TranscriptSegment> {
    let mut segs: Vec<TranscriptSegment> = Vec::new();
    let push_step = |segs: &mut Vec<TranscriptSegment>, key_seed: &str, step: ActivityStep| {
        if let Some(TranscriptSegment::ActivityGroup { steps, .. }) = segs.last_mut() {
            steps.push(step);
        } else {
            segs.push(TranscriptSegment::ActivityGroup {
                key: format!("{thread_id}:{key_seed}"),
                steps: vec![step],
                trailing_wait: false,
            });
        }
    };

    for (mi, msg) in messages.iter().enumerate() {
        if msg.role == "user" {
            segs.push(TranscriptSegment::User { msg_idx: mi });
            continue;
        }
        let this_streaming = streaming_msg_idx == Some(mi);
        if !msg.thinking.is_empty() {
            let actively_thinking =
                this_streaming && msg.text.is_empty() && msg.tool_calls.is_empty();
            push_step(
                &mut segs,
                &format!("m{mi}:{}", msg.id),
                ActivityStep::Thinking {
                    msg_idx: mi,
                    actively_thinking,
                },
            );
        }
        if !msg.text.is_empty() {
            segs.push(TranscriptSegment::AssistantText { msg_idx: mi });
        } else if this_streaming && msg.thinking.is_empty() && msg.tool_calls.is_empty() {
            if let Some(TranscriptSegment::ActivityGroup { trailing_wait, .. }) = segs.last_mut() {
                *trailing_wait = true;
            } else {
                segs.push(TranscriptSegment::AssistantWaiting);
            }
        }
        for ti in 0..msg.tool_calls.len() {
            push_step(
                &mut segs,
                &format!("m{mi}:t{ti}:{}", msg.id),
                ActivityStep::Tool {
                    msg_idx: mi,
                    tool_idx: ti,
                },
            );
        }
    }
    segs
}

fn render_activity_step(
    ui: &mut egui::Ui,
    step: &ActivityStep,
    messages: &mut [super::ChatMessage],
    show_spinner: bool,
) -> Option<(usize, usize, bool, bool)> {
    match *step {
        ActivityStep::Thinking {
            msg_idx,
            actively_thinking,
        } => {
            let msg = &mut messages[msg_idx];
            render_thinking_block(
                ui,
                &msg.thinking,
                &mut msg.thinking_expanded,
                actively_thinking,
                show_spinner,
            );
            None
        }
        ActivityStep::Tool { msg_idx, tool_idx } => {
            let tc = &mut messages[msg_idx].tool_calls[tool_idx];
            render_tool_row(ui, tc, show_spinner)
                .map(|(allow, always)| (msg_idx, tool_idx, allow, always))
        }
    }
}

fn render_activity_group(
    ui: &mut egui::Ui,
    key: &str,
    steps: &[ActivityStep],
    trailing_wait: bool,
    messages: &mut [super::ChatMessage],
    expanded_groups: &mut std::collections::HashSet<String>,
) -> Option<(usize, usize, bool, bool)> {
    let mut decision: Option<(usize, usize, bool, bool)> = None;

    // Single step: render directly without an extra group wrapper.
    if steps.len() == 1 && !trailing_wait {
        return render_activity_step(ui, &steps[0], messages, true);
    }

    let mut tool_count = 0usize;
    let mut thought_count = 0usize;
    let mut any_running = trailing_wait;
    let mut any_error = false;
    for step in steps {
        match *step {
            ActivityStep::Thinking {
                actively_thinking, ..
            } => {
                thought_count += 1;
                if actively_thinking {
                    any_running = true;
                }
            }
            ActivityStep::Tool { msg_idx, tool_idx } => {
                tool_count += 1;
                match messages[msg_idx].tool_calls[tool_idx].status {
                    ToolCallStatus::Running => any_running = true,
                    ToolCallStatus::Error | ToolCallStatus::Denied => any_error = true,
                    _ => {}
                }
            }
        }
    }

    let is_expanded = expanded_groups.contains(key);
    let summary = {
        let mut parts: Vec<String> = Vec::new();
        if tool_count > 0 {
            parts.push(format!(
                "{tool_count} tool {}",
                if tool_count == 1 { "call" } else { "calls" }
            ));
        }
        if thought_count > 0 {
            parts.push(format!(
                "{thought_count} {}",
                if thought_count == 1 {
                    "thought"
                } else {
                    "thoughts"
                }
            ));
        }
        if any_running {
            format!("Working · {}", parts.join(" · "))
        } else {
            parts.join(" · ")
        }
    };

    // Clickable group summary row
    let row_w = ui.available_width().max(80.0);
    let (hdr_r, hdr_resp) = ui.allocate_exact_size(Vec2::new(row_w, 24.0), Sense::click());
    if hdr_resp.hovered() {
        ui.painter()
            .rect_filled(hdr_r, 6.0, theme::panel_dark());
    }
    let chev_r = Rect::from_center_size(
        Pos2::new(hdr_r.min.x + 10.0, hdr_r.center().y),
        Vec2::splat(12.0),
    );
    ti::paint(
        ui.painter(),
        chev_r,
        if is_expanded {
            "chevron-down"
        } else {
            "chevron-right"
        },
        text_muted(),
    );

    let mut text_x = hdr_r.min.x + 22.0;
    if any_running {
        let sp_r = Rect::from_center_size(
            Pos2::new(text_x + 6.0, hdr_r.center().y),
            Vec2::splat(12.0),
        );
        paint_compact_spinner(ui, sp_r, text_muted());
        text_x += 18.0;
    }

    let label_col = if any_error && !any_running {
        Color32::from_rgb(218, 134, 134)
    } else if hdr_resp.hovered() {
        text_bright()
    } else {
        text_muted()
    };
    let max_summary_w = (hdr_r.max.x - text_x - 6.0).max(40.0);
    let g = layout_ellipsized_single_line(
        ui.painter(),
        &summary,
        FontId::proportional(12.0),
        label_col,
        max_summary_w,
    );
    ui.painter().galley(
        Pos2::new(text_x, hdr_r.center().y - g.size().y / 2.0),
        g,
        label_col,
    );

    if hdr_resp.clicked() {
        if is_expanded {
            expanded_groups.remove(key);
        } else {
            expanded_groups.insert(key.to_string());
        }
    }

    if is_expanded {
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let start_y = ui.cursor().min.y;
            ui.add_space(12.0);
            let inner = ui.vertical(|ui| {
                ui.set_width((row_w - 14.0).max(60.0));
                for (idx, step) in steps.iter().enumerate() {
                    if let Some(dec) = render_activity_step(ui, step, messages, false) {
                        decision = Some(dec);
                    }
                    if idx + 1 < steps.len() {
                        ui.add_space(2.0);
                    }
                }
            });
            let rail_x = inner.response.rect.min.x - 6.0;
            ui.painter().line_segment(
                [
                    Pos2::new(rail_x, start_y + 2.0),
                    Pos2::new(rail_x, inner.response.rect.max.y - 2.0),
                ],
                Stroke::new(1.5, border_subtle()),
            );
        });
    } else {
        // Collapsed: always surface any pending approval cards, plus the most recent step.
        let mut pending_indices: Vec<usize> = Vec::new();
        for (idx, step) in steps.iter().enumerate() {
            if let ActivityStep::Tool { msg_idx, tool_idx } = *step {
                if messages[msg_idx].tool_calls[tool_idx].status == ToolCallStatus::AwaitingApproval
                {
                    pending_indices.push(idx);
                }
            }
        }
        let last_idx = steps.len().checked_sub(1);

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            let start_y = ui.cursor().min.y;
            ui.add_space(12.0);
            let inner = ui.vertical(|ui| {
                ui.set_width((row_w - 14.0).max(60.0));
                for &pi in &pending_indices {
                    if let Some(dec) = render_activity_step(ui, &steps[pi], messages, false) {
                        decision = Some(dec);
                    }
                    ui.add_space(3.0);
                }
                if let Some(li) = last_idx {
                    if !pending_indices.contains(&li) {
                        if let Some(dec) = render_activity_step(ui, &steps[li], messages, false) {
                            decision = Some(dec);
                        }
                    }
                }
            });
            let rail_x = inner.response.rect.min.x - 6.0;
            ui.painter().line_segment(
                [
                    Pos2::new(rail_x, start_y + 2.0),
                    Pos2::new(rail_x, inner.response.rect.max.y - 2.0),
                ],
                Stroke::new(1.5, border_subtle()),
            );
        });
    }

    decision
}

fn render_thinking_block(
    ui: &mut egui::Ui,
    thinking: &str,
    expanded: &mut bool,
    actively_thinking: bool,
    show_spinner: bool,
) {
    let row_w = ui.available_width().max(80.0);
    let (row_r, resp) = ui.allocate_exact_size(Vec2::new(row_w, 24.0), Sense::click());
    if resp.hovered() || *expanded {
        ui.painter()
            .rect_filled(row_r, 6.0, theme::panel_dark());
    }
    let chev = if *expanded {
        "chevron-down"
    } else {
        "chevron-right"
    };
    let ir = Rect::from_center_size(
        Pos2::new(row_r.min.x + 12.0, row_r.center().y),
        Vec2::splat(12.0),
    );
    if actively_thinking && show_spinner {
        paint_compact_spinner(ui, ir, text_muted());
    } else {
        ti::paint(ui.painter(), ir, chev, text_faint());
    }
    let label = if actively_thinking {
        "Thinking…"
    } else {
        "Thought"
    };
    let g = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(12.0), text_muted());
    ui.painter().galley(
        Pos2::new(row_r.min.x + 25.0, row_r.center().y - g.size().y / 2.0),
        g,
        text_muted(),
    );
    if resp.clicked() {
        *expanded = !*expanded;
    }

    if *expanded {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let start_y = ui.cursor().min.y;
            ui.add_space(10.0);
            let inner = ui.vertical(|ui| {
                let think_w = (row_w - 14.0).max(60.0);
                ui.set_width(think_w);
                ui.set_max_width(think_w);
                ui.add(
                    egui::Label::new(RichText::new(thinking).size(12.0).color(text_muted())).wrap(),
                );
            });
            let rail_x = inner.response.rect.min.x - 7.0;
            ui.painter().line_segment(
                [
                    Pos2::new(rail_x, start_y + 2.0),
                    Pos2::new(rail_x, inner.response.rect.max.y - 2.0),
                ],
                Stroke::new(2.0, border_subtle()),
            );
        });
    }
}

fn render_tool_row(
    ui: &mut egui::Ui,
    tc: &mut ToolCallRecord,
    show_spinner: bool,
) -> Option<(bool, bool)> {
    let mut decision = None;

    // Awaiting approval gets a prominent, clean approval card
    if tc.status == ToolCallStatus::AwaitingApproval {
        Frame::new()
            .fill(composer_bg())
            .corner_radius(CornerRadius::same(8))
            .stroke(Stroke::new(1.0, Color32::from_rgb(122, 98, 42)))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().max(80.0));
                ui.horizontal_top(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    ti::paint(ui.painter(), ir, tool_icon(&tc.name), theme::warn());
                    ui.add(
                        egui::Label::new(
                            RichText::new(tool_human_title(tc))
                                .size(12.5)
                                .strong()
                                .color(text_bright()),
                        )
                        .wrap(),
                    );
                });
                if let Some(preview) = tool_approval_preview(tc) {
                    ui.add_space(6.0);
                    Frame::new()
                        .fill(code_bg())
                        .corner_radius(CornerRadius::same(6))
                        .stroke(Stroke::new(1.0, border_subtle()))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width().max(60.0));
                            ui.label(
                                RichText::new(preview)
                                    .font(FontId::monospace(11.0))
                                    .color(theme::text()),
                            );
                        });
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if pill_button(ui, "Allow", theme::accent(), theme::text_on(theme::accent())).clicked() {
                        decision = Some((true, false));
                    }
                    if pill_button(ui, "Always allow", pill_bg(), theme::text()).clicked() {
                        decision = Some((true, true));
                    }
                    if pill_button(ui, "Deny", Color32::TRANSPARENT, text_muted()).clicked() {
                        decision = Some((false, false));
                    }
                });
            });
        return decision;
    }

    // Standard compact inline tool row
    let title = tool_human_title(tc);
    let row_w = ui.available_width().max(80.0);
    let (row_r, resp) = ui.allocate_exact_size(Vec2::new(row_w, 26.0), Sense::click());
    if resp.hovered() || tc.expanded {
        ui.painter().rect_filled(row_r, 6.0, theme::panel_dark());
    }

    let icon_r = Rect::from_center_size(Pos2::new(row_r.min.x + 12.0, row_r.center().y), Vec2::splat(13.0));
    match tc.status {
        ToolCallStatus::Running => {
            if show_spinner {
                paint_compact_spinner(ui, icon_r, theme::select());
            } else {
                ti::paint(ui.painter(), icon_r, tool_icon(&tc.name), theme::select());
            }
        }
        ToolCallStatus::Done => {
            ti::paint(ui.painter(), icon_r, tool_icon(&tc.name), OK_GREEN);
        }
        ToolCallStatus::Error | ToolCallStatus::Denied => {
            ti::paint(ui.painter(), icon_r, "x", theme::error());
        }
        ToolCallStatus::AwaitingApproval => {}
    }

    let title_col = if matches!(tc.status, ToolCallStatus::Error | ToolCallStatus::Denied) {
        theme::error()
    } else {
        text_muted()
    };
    let max_title_w = (row_r.width() - 48.0).max(40.0);
    let g = layout_ellipsized_single_line(
        ui.painter(),
        &title,
        FontId::proportional(12.0),
        title_col,
        max_title_w,
    );
    ui.painter().galley(
        Pos2::new(row_r.min.x + 25.0, row_r.center().y - g.size().y / 2.0),
        g,
        title_col,
    );

    if resp.hovered() || tc.expanded {
        let chev_r = Rect::from_center_size(
            Pos2::new(row_r.max.x - 12.0, row_r.center().y),
            Vec2::splat(12.0),
        );
        ti::paint(
            ui.painter(),
            chev_r,
            if tc.expanded {
                "chevron-down"
            } else {
                "chevron-right"
            },
            text_faint(),
        );
    }

    if resp.clicked() {
        tc.expanded = !tc.expanded;
    }

    if tc.expanded {
        let code_input = tc.input.get("code").and_then(|v| v.as_str());
        let pretty_input = if code_input.is_none() {
            let s = serde_json::to_string_pretty(&tc.input).unwrap_or_default();
            (!s.is_empty() && s != "{}" && s != "null").then_some(s)
        } else {
            None
        };
        let has_input = code_input.is_some() || pretty_input.is_some();
        if has_input || !tc.output_preview.is_empty() {
            ui.add_space(4.0);
            Frame::new()
                .fill(code_bg())
                .corner_radius(CornerRadius::same(6))
                .stroke(Stroke::new(1.0, border_subtle()))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width().max(60.0));
                    if let Some(code) = code_input {
                        ui.label(
                            RichText::new(truncate_label(code, 1200))
                                .font(FontId::monospace(11.0))
                                .color(Color32::from_rgb(198, 208, 228)),
                        );
                    } else if let Some(pretty) = &pretty_input {
                        ui.label(
                            RichText::new(truncate_label(pretty, 1000))
                                .font(FontId::monospace(10.5))
                                .color(text_muted()),
                        );
                    }
                    if !tc.output_preview.is_empty() {
                        if has_input {
                            ui.add_space(4.0);
                            ui.separator();
                            ui.add_space(2.0);
                        }
                        let col = if tc.is_error { theme::error() } else { text_muted() };
                        ui.label(
                            RichText::new(truncate_label(&tc.output_preview, 1200))
                                .font(FontId::monospace(10.5))
                                .color(col),
                        );
                    }
                });
        }
    }

    decision
}

fn tool_icon(name: &str) -> &'static str {
    match name {
        "execute_luau" | "run_luau" | "read_output" | "get_console_output" => "terminal",
        "multi_edit" | "script_read" | "get_source" | "set_source" => "code",
        "search_game_tree"
        | "inspect_instance"
        | "script_search"
        | "script_grep"
        | "search_asset"
        | "get_tree"
        | "get_properties"
        | "grep_scripts"
        | "session_info" => "search",
        "screen_capture" | "screenshot" | "set_camera" => "photo",
        "start_stop_play" | "play" | "stop" | "send_input" => "player-play-filled",
        "insert_asset" | "insert_model" | "create_instance" | "clone_instance" => "package",
        "delete_instances" => "trash",
        "update_plan" | "complete_todo_items" | "finalize_plan" => "list-check",
        _ => "sparkles",
    }
}

fn tool_human_title(tc: &ToolCallRecord) -> String {
    let running = tc.status == ToolCallStatus::Running;
    let target = tc
        .input
        .get("file_path")
        .or_else(|| tc.input.get("target_file"))
        .or_else(|| tc.input.get("path"))
        .or_else(|| tc.input.get("parent"))
        .or_else(|| tc.input.get("pattern"))
        .or_else(|| tc.input.get("query"))
        .or_else(|| tc.input.get("keywords"))
        .or_else(|| tc.input.get("assetName"))
        .or_else(|| tc.input.get("name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    match tc.name.as_str() {
        "execute_luau" | "run_luau" => if running { "Running Luau…" } else { "Ran Luau" }.into(),
        "multi_edit" | "set_source" => match target {
            Some(p) => format!("{} {p}", if running { "Editing" } else { "Edited" }),
            None => if running { "Editing script…" } else { "Edited script" }.into(),
        },
        "script_read" | "get_source" => match target {
            Some(p) => format!("{} {p}", if running { "Reading" } else { "Read" }),
            None => "Read script".into(),
        },
        "search_game_tree" | "get_tree" => match target {
            Some(p) => format!("{} {p}", if running { "Exploring" } else { "Explored" }),
            None => if running { "Exploring place…" } else { "Explored place" }.into(),
        },
        "inspect_instance" | "get_properties" => match target {
            Some(p) => format!("{} {p}", if running { "Inspecting" } else { "Inspected" }),
            None => "Inspected instance".into(),
        },
        "set_properties" => match target {
            Some(p) => format!("{} {p}", if running { "Updating" } else { "Updated" }),
            None => "Updated properties".into(),
        },
        "create_instance" => {
            let cls = tc.input.get("class").and_then(|v| v.as_str()).unwrap_or("Instance");
            format!("{} {cls}", if running { "Creating" } else { "Created" })
        }
        "clone_instance" => match target {
            Some(p) => format!("{} {p}", if running { "Cloning" } else { "Cloned" }),
            None => "Cloned instance".into(),
        },
        "move_instance" => match target {
            Some(p) => format!("{} {p}", if running { "Moving" } else { "Moved" }),
            None => "Moved instance".into(),
        },
        "delete_instances" => if running { "Deleting instances…" } else { "Deleted instances" }.into(),
        "script_search" | "script_grep" | "grep_scripts" => match target {
            Some(q) => format!("{} \"{q}\"", if running { "Searching" } else { "Searched" }),
            None => "Searched scripts".into(),
        },
        "get_studio_state" | "session_info" => "Checked Studio state".into(),
        "get_console_output" | "read_output" => "Checked Output console".into(),
        "screen_capture" | "screenshot" => {
            if running { "Capturing viewport…" } else { "Captured viewport" }.into()
        }
        "set_camera" => "Moved camera".into(),
        "play" => if running { "Starting Play…" } else { "Started Play mode" }.into(),
        "stop" => if running { "Stopping Play…" } else { "Stopped Play mode" }.into(),
        "capture_profile" => if running { "Profiling…" } else { "Captured profile" }.into(),
        "undo" => "Undid last change".into(),
        "redo" => "Redid change".into(),
        "start_stop_play" => {
            let start = tc.input.get("is_start").and_then(|v| v.as_bool()).unwrap_or(true);
            if start { "Started Play mode".into() } else { "Stopped Play mode".into() }
        }
        "search_asset" => match target {
            Some(q) => format!("Searched Creator Store for \"{q}\""),
            None => "Searched Creator Store".into(),
        },
        "insert_asset" => {
            let id = tc.input.get("assetId").and_then(|v| v.as_u64()).unwrap_or(0);
            match target {
                Some(n) => format!("Inserted {n} (#{id})"),
                None => format!("Inserted asset #{id}"),
            }
        }
        "update_plan" => "Updated plan".into(),
        "complete_todo_items" => "Completed plan step".into(),
        "finalize_plan" => "Finalized plan".into(),
        other => other.to_string(),
    }
}

fn tool_approval_preview(tc: &ToolCallRecord) -> Option<String> {
    match tc.name.as_str() {
        "execute_luau" | "run_luau" => tc
            .input
            .get("code")
            .and_then(|v| v.as_str())
            .map(|c| truncate_label(c, 420)),
        "multi_edit" => {
            let path = tc
                .input
                .get("file_path")
                .and_then(|v| v.as_str())
                .unwrap_or("script");
            let count = tc
                .input
                .get("edits")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            Some(format!("{path} ({count} edit(s))"))
        }
        "insert_asset" => {
            let id = tc.input.get("assetId").and_then(|v| v.as_u64()).unwrap_or(0);
            let name = tc
                .input
                .get("assetName")
                .and_then(|v| v.as_str())
                .unwrap_or("Asset");
            Some(format!("Asset #{id} — {name}"))
        }
        _ => {
            let pretty = serde_json::to_string_pretty(&tc.input).unwrap_or_default();
            if pretty.is_empty() || pretty == "{}" {
                None
            } else {
                Some(truncate_label(&pretty, 360))
            }
        }
    }
}

fn starter_chip(ui: &mut egui::Ui, icon: &str, label: &str) -> egui::Response {
    let w = ui.available_width().min(320.0);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
    let bg = if resp.hovered() {
        pill_bg()
    } else {
        composer_bg()
    };
    let border = if resp.hovered() {
        composer_border()
    } else {
        border_subtle()
    };
    ui.painter().rect_filled(r, 8.0, bg);
    ui.painter()
        .rect_stroke(r, 8.0, Stroke::new(1.0, border), StrokeKind::Inside);
    let ir = Rect::from_center_size(Pos2::new(r.min.x + 17.0, r.center().y), Vec2::splat(14.0));
    ti::paint(ui.painter(), ir, icon, text_muted());
    let g = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(12.5), theme::text());
    ui.painter().galley(
        Pos2::new(r.min.x + 32.0, r.center().y - g.size().y / 2.0),
        g,
        theme::text(),
    );
    resp
}

fn icon_btn(
    ui: &mut egui::Ui,
    icon: &str,
    icon_sz: f32,
    box_sz: f32,
    color: Color32,
    tooltip: &str,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(box_sz), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 6.0, pill_bg());
    }
    let ir = Rect::from_center_size(r.center(), Vec2::splat(icon_sz));
    ti::paint(
        ui.painter(),
        ir,
        icon,
        if resp.hovered() { text_bright() } else { color },
    );
    resp.on_hover_text(tooltip)
}

fn context_ring_color(fraction: f32) -> Color32 {
    if fraction >= 0.85 {
        theme::error()
    } else if fraction >= 0.65 {
        theme::warn()
    } else {
        theme::accent()
    }
}

fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 10_000 {
        format!("{:.0}k", n as f64 / 1_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Circular context window occupancy ring, clickable for breakdown.
fn render_context_ring_btn(ui: &mut egui::Ui, snap: &ContextSnapshot) -> egui::Response {
    let pct = (snap.fraction * 100.0).round() as u32;
    let ring_col = context_ring_color(snap.fraction);
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    ui.painter().circle_filled(
        r.center(),
        12.0,
        if resp.hovered() { pill_bg() } else { composer_bg() },
    );
    ui.painter()
        .circle_stroke(r.center(), 12.0, Stroke::new(1.0, composer_border()));

    let center = r.center();
    let radius = 6.8;
    let track_col = Color32::from_rgb(60, 64, 78);
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(2.2, track_col));

    // Sweep clockwise from 12 o'clock (-PI/2).
    let frac = snap.fraction.clamp(0.0, 1.0);
    if frac > 0.001 {
        let sweep = frac * std::f32::consts::TAU;
        let steps = ((frac * 36.0).ceil() as usize).clamp(3, 40);
        let mut pts = Vec::with_capacity(steps + 1);
        for s in 0..=steps {
            let a = -std::f32::consts::FRAC_PI_2 + sweep * (s as f32 / steps as f32);
            pts.push(Pos2::new(
                center.x + radius * a.cos(),
                center.y + radius * a.sin(),
            ));
        }
        ui.painter()
            .add(egui::Shape::line(pts, Stroke::new(2.2, ring_col)));
    }

    let est_tag = if snap.exact { "" } else { " (est.)" };
    resp.on_hover_text(format!(
        "Context window: {} / {} ({pct}%){est_tag}\nClick for breakdown",
        format_tokens(snap.used_tokens),
        format_tokens(snap.max_tokens),
    ))
}

fn render_context_popup_body(ui: &mut egui::Ui, width: f32, snap: &ContextSnapshot) -> bool {
    let pct = snap.fraction * 100.0;
    let ring_col = context_ring_color(snap.fraction);
    let remaining = snap.max_tokens.saturating_sub(snap.used_tokens);

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Context window")
                .size(12.5)
                .strong()
                .color(text_bright()),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{pct:.1}%"))
                    .size(12.0)
                    .strong()
                    .color(ring_col),
            );
        });
    });

    let sub = format!(
        "{} · {}",
        truncate_label(&snap.model_label, 28),
        if snap.exact { "exact" } else { "estimated" }
    );
    ui.label(RichText::new(sub).size(10.5).color(text_faint()));
    ui.add_space(6.0);

    // Segmented progress bar: System & tools + Conversation + Free
    let (bar_r, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
    ui.painter().rect_filled(bar_r, 3.0, pill_bg());
    let max_f = snap.max_tokens.max(1) as f32;
    let sys_frac = (snap.system_and_tools_est as f32 / max_f).clamp(0.0, 1.0);
    let total_frac = snap.fraction.clamp(0.0, 1.0);
    let total_w = bar_r.width() * total_frac;
    let sys_w = (bar_r.width() * sys_frac).min(total_w);
    if total_w > 0.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(bar_r.min, Vec2::new(total_w, bar_r.height())),
            3.0,
            ring_col,
        );
    }
    if sys_w > 0.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(bar_r.min, Vec2::new(sys_w, bar_r.height())),
            3.0,
            Color32::from_rgb(106, 118, 152),
        );
    }

    if snap.used_tokens > 0 {
        ui.add_space(3.0);
        ui.label(
            RichText::new(format!(
                "System & tools ~{} · Messages ~{}",
                format_tokens(snap.system_and_tools_est),
                format_tokens(snap.conversation_est),
            ))
            .size(10.0)
            .color(text_faint()),
        );
    }

    ui.add_space(5.0);
    context_kv_row(
        ui,
        "Used",
        &format!(
            "{} / {}",
            format_tokens(snap.used_tokens),
            format_tokens(snap.max_tokens)
        ),
        text_bright(),
    );
    context_kv_row(
        ui,
        "Remaining",
        &format!("{} tokens", format_tokens(remaining)),
        text_muted(),
    );
    if let Some(inp) = snap.last_input {
        let val = if let Some(cached) = snap.cache_read.filter(|&c| c > 0) {
            format!("{} ({} cached)", format_tokens(inp), format_tokens(cached))
        } else {
            format_tokens(inp)
        };
        context_kv_row(ui, "Last prompt", &val, text_muted());
    }
    if let Some(out) = snap.last_output {
        context_kv_row(ui, "Last reply", &format_tokens(out), text_muted());
    }
    if snap.session_total > 0 {
        context_kv_row(
            ui,
            "Thread total",
            &format!("{} tokens", format_tokens(snap.session_total)),
            text_faint(),
        );
    }

    ui.add_space(4.0);
    ui.separator();
    menu_row_btn(ui, width, "edit", "Start new chat", false)
}

fn context_kv_row(ui: &mut egui::Ui, label: &str, value: &str, value_col: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(11.0).color(text_muted()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(value).size(11.0).color(value_col));
        });
    });
}

fn icon_circle_btn(
    ui: &mut egui::Ui,
    icon: &str,
    icon_sz: f32,
    diameter: f32,
    bg: Color32,
    fg: Color32,
    tooltip: &str,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let fill = if resp.hovered() && bg == Color32::TRANSPARENT {
        pill_bg()
    } else if resp.hovered() && bg == pill_bg() {
        pill_hover()
    } else {
        bg
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().circle_filled(r.center(), diameter / 2.0, fill);
    }
    let ir = Rect::from_center_size(r.center(), Vec2::splat(icon_sz));
    ti::paint(ui.painter(), ir, icon, fg);
    resp.on_hover_text(tooltip)
}

fn pill_button(ui: &mut egui::Ui, label: &str, bg: Color32, fg: Color32) -> egui::Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(12.0), fg);
    let (r, resp) = ui.allocate_exact_size(Vec2::new(g.size().x + 20.0, 26.0), Sense::click());
    let fill = if resp.hovered() {
        if bg == Color32::TRANSPARENT {
            pill_bg()
        } else if bg == pill_bg() {
            pill_hover()
        } else {
            bg.gamma_multiply(1.12)
        }
    } else {
        bg
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(r, 13.0, fill);
    }
    ui.painter().galley(
        Pos2::new(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    resp
}

fn menu_row_btn(ui: &mut egui::Ui, width: f32, icon: &str, label: &str, danger: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 5.0, pill_bg());
    }
    let fg = if danger { theme::error() } else { theme::text() };
    let ir = Rect::from_center_size(Pos2::new(r.min.x + 14.0, r.center().y), Vec2::splat(14.0));
    ti::paint(ui.painter(), ir, icon, if danger { theme::error() } else { text_muted() });
    let g = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(12.5), fg);
    ui.painter().galley(
        Pos2::new(r.min.x + 28.0, r.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    resp.clicked()
}

fn model_picker_row(
    ui: &mut egui::Ui,
    width: f32,
    primary: &str,
    subtitle: Option<&str>,
    selected: bool,
) -> bool {
    let height = if subtitle.is_some() { 38.0 } else { 26.0 };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, 5.0, pill_hover());
    } else if selected {
        ui.painter().rect_filled(r, 5.0, pill_bg());
    }
    let text_right = if selected { r.max.x - 24.0 } else { r.max.x - 8.0 };
    let clip = Rect::from_min_max(Pos2::new(r.min.x + 8.0, r.min.y), Pos2::new(text_right, r.max.y));
    let p = ui.painter().with_clip_rect(clip);
    let primary_col = if selected { text_bright() } else { theme::text() };
    if let Some(sub) = subtitle {
        let g1 = p.layout_no_wrap(primary.into(), FontId::proportional(12.0), primary_col);
        let g2 = p.layout_no_wrap(sub.into(), FontId::monospace(10.0), text_faint());
        p.galley(Pos2::new(r.min.x + 8.0, r.min.y + 4.0), g1, primary_col);
        p.galley(Pos2::new(r.min.x + 8.0, r.min.y + 21.0), g2, text_faint());
    } else {
        let g1 = p.layout_no_wrap(primary.into(), FontId::proportional(12.0), primary_col);
        p.galley(
            Pos2::new(r.min.x + 8.0, r.center().y - g1.size().y / 2.0),
            g1,
            primary_col,
        );
    }
    if selected {
        let cr = Rect::from_center_size(Pos2::new(r.max.x - 13.0, r.center().y), Vec2::splat(13.0));
        ti::paint(ui.painter(), cr, "check", theme::accent());
    }
    resp.clicked()
}

/// Converts raw Roblox/BYOK HTTP or JSON errors into a concise human-readable line.
fn friendly_error_text(raw: &str) -> String {
    if let Some(json_start) = raw.find('{') {
        let prefix = raw[..json_start].trim().trim_end_matches(':').trim();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw[json_start..]) {
            if let Some(msg) = v.get("error").and_then(|s| s.as_str()) {
                return msg.to_string();
            }
            if let Some(msg) = v
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|s| s.as_str())
            {
                let clean = msg.trim();
                if !clean.is_empty() {
                    return if prefix.is_empty() {
                        truncate_label(clean, 220)
                    } else {
                        truncate_label(&format!("{prefix}: {clean}"), 220)
                    };
                }
            }
            if let Some(arr) = v.get("detail").and_then(|d| d.as_array()) {
                if let Some(first) = arr.first() {
                    let m = first.get("msg").and_then(|s| s.as_str()).unwrap_or("Validation error");
                    return format!("Roblox API error: {m}");
                }
            }
        }
    }
    truncate_label(raw, 180)
}

/// Full GitHub-Flavored Markdown renderer for assistant messages:
/// fenced code blocks (with Copy), GFM tables, headings (#..######),
/// bullet/numbered/task lists with hanging indents, blockquotes, horizontal
/// rules, and inline bold/italic/bold-italic/strikethrough/code/links.
fn render_markdown(ui: &mut egui::Ui, text: &str) {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let mut i = 0usize;
    let mut block_idx = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();

        // 1. Fenced code blocks (``` or ~~~)
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            let mut code_buf = String::new();
            i += 1;
            while i < lines.len() {
                if is_fence_close(lines[i].trim_start(), fence_char, fence_len) {
                    i += 1;
                    break;
                }
                if !code_buf.is_empty() {
                    code_buf.push('\n');
                }
                code_buf.push_str(lines[i]);
                i += 1;
            }
            render_code_block(ui, lang, &code_buf, block_idx);
            block_idx += 1;
            continue;
        }

        // 2. Blank lines
        if trimmed.is_empty() {
            ui.add_space(5.0);
            i += 1;
            continue;
        }

        // 3. Horizontal rule (---, ***, ___)
        if is_horizontal_rule(trimmed) {
            ui.add_space(6.0);
            let w = ui.available_width().max(40.0);
            let (r, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
            ui.painter().line_segment(
                [Pos2::new(r.min.x, r.center().y), Pos2::new(r.max.x, r.center().y)],
                Stroke::new(1.0, border_subtle()),
            );
            ui.add_space(6.0);
            i += 1;
            continue;
        }

        // 4. Headings (# .. ######)
        if let Some((level, heading_text)) = parse_heading(trimmed) {
            let (top_sp, size) = match level {
                1 => (8.0, 16.0),
                2 => (7.0, 14.8),
                3 => (6.0, 13.8),
                4 => (5.0, 13.0),
                _ => (4.0, 12.5),
            };
            ui.add_space(top_sp);
            let job = build_inline_job(heading_text, size, text_bright(), true);
            ui.add(egui::Label::new(job).wrap());
            ui.add_space(2.0);
            i += 1;
            continue;
        }

        // 5. GFM Tables (header line + |---| separator line + body rows)
        if i + 1 < lines.len() && line.contains('|') {
            if let Some(aligns) = parse_table_separator(lines[i + 1]) {
                let headers = split_table_cells(line);
                if !headers.is_empty() {
                    i += 2;
                    let mut rows: Vec<Vec<String>> = Vec::new();
                    while i < lines.len() {
                        let rline = lines[i];
                        let rtrim = rline.trim();
                        if rtrim.is_empty()
                            || !rtrim.contains('|')
                            || parse_fence_open(rtrim).is_some()
                        {
                            break;
                        }
                        rows.push(split_table_cells(rline));
                        i += 1;
                    }
                    render_markdown_table(ui, &headers, &aligns, &rows, block_idx);
                    block_idx += 1;
                    continue;
                }
            }
        }

        // 6. Blockquotes (> ...)
        if trimmed.starts_with('>') {
            let mut quote_lines: Vec<&str> = Vec::new();
            while i < lines.len() {
                let qt = lines[i].trim_start();
                if let Some(rest) = qt.strip_prefix('>') {
                    quote_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                    i += 1;
                } else {
                    break;
                }
            }
            render_blockquote(ui, &quote_lines);
            block_idx += 1;
            continue;
        }

        // 7. Task list item (- [ ] / - [x])
        if let Some((indent_lvl, checked, rest)) = parse_task_item(line) {
            render_task_item(ui, indent_lvl, checked, rest);
            i += 1;
            continue;
        }

        // 8. Bullet list item (- / * / +)
        if let Some((indent_lvl, rest)) = parse_bullet_item(line) {
            render_bullet_item(ui, indent_lvl, rest);
            i += 1;
            continue;
        }

        // 9. Ordered list item (1. / 2) )
        if let Some((indent_lvl, num_label, rest)) = parse_ordered_item(line) {
            render_ordered_item(ui, indent_lvl, num_label, rest);
            i += 1;
            continue;
        }

        // 10. Regular paragraph line
        render_inline_markdown(ui, line);
        i += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableAlign {
    Left,
    Center,
    Right,
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, &str)> {
    let ch = trimmed.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    if count < 3 {
        return None;
    }
    let rest = trimmed[count..].trim();
    // Inline code starting with ```foo``` on a single line is not a fenced block.
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some((ch, count, rest))
}

fn is_fence_close(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for c in trimmed.chars() {
        if c == ' ' || c == '\t' {
            continue;
        }
        if c == '-' || c == '*' || c == '_' {
            match marker {
                None => marker = Some(c),
                Some(m) if m != c => return false,
                _ => {}
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(after_sp) = rest.strip_prefix(' ') {
            let text = after_sp.trim_end_matches('#').trim();
            if !text.is_empty() {
                return Some((hashes, text));
            }
        }
    }
    None
}

fn parse_table_separator(line: &str) -> Option<Vec<TableAlign>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') && !trimmed.contains('-') {
        return None;
    }
    let cells = split_table_cells(trimmed);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let c = cell.trim();
        if c.is_empty() {
            return None;
        }
        let left = c.starts_with(':');
        let right = c.ends_with(':');
        let core = c.trim_start_matches(':').trim_end_matches(':');
        if core.is_empty() || !core.bytes().all(|b| b == b'-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => TableAlign::Center,
            (false, true) => TableAlign::Right,
            _ => TableAlign::Left,
        });
    }
    Some(aligns)
}

fn split_table_cells(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(stripped) = s.strip_prefix('|') {
        s = stripped;
    }
    if let Some(stripped) = s.strip_suffix('|') {
        // Keep trailing escaped pipe (`\|`) intact.
        if !stripped.ends_with('\\') {
            s = stripped;
        }
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next == '|' {
                    cur.push('|');
                    chars.next();
                    continue;
                }
            }
            cur.push(c);
        } else if c == '`' {
            in_code = !in_code;
            cur.push(c);
        } else if c == '|' && !in_code {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn parse_task_item(line: &str) -> Option<(usize, bool, &str)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    let trimmed = &line[leading..];
    let after_bullet = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    if let Some(rest) = after_bullet.strip_prefix("[ ] ") {
        Some((leading / 2, false, rest))
    } else if let Some(rest) = after_bullet
        .strip_prefix("[x] ")
        .or_else(|| after_bullet.strip_prefix("[X] "))
    {
        Some((leading / 2, true, rest))
    } else {
        None
    }
}

fn parse_bullet_item(line: &str) -> Option<(usize, &str)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    let trimmed = &line[leading..];
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    Some((leading / 2, rest))
}

fn parse_ordered_item(line: &str) -> Option<(usize, &str, &str)> {
    let leading = line.bytes().take_while(|&b| b == b' ').count();
    let trimmed = &line[leading..];
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after_num = &trimmed[digits..];
    let (sep_len, rest) = if let Some(r) = after_num.strip_prefix(". ") {
        (1, r)
    } else if let Some(r) = after_num.strip_prefix(") ") {
        (1, r)
    } else {
        return None;
    };
    Some((leading / 2, &trimmed[..digits + sep_len], rest))
}

fn render_markdown_table(
    ui: &mut egui::Ui,
    headers: &[String],
    aligns: &[TableAlign],
    rows: &[Vec<String>],
    block_idx: usize,
) {
    let col_count = headers
        .len()
        .max(aligns.len())
        .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
    if col_count == 0 {
        return;
    }

    const CELL_PAD_X: f32 = 20.0;
    let avail_w = ui.available_width().max(120.0);
    let inner_w = (avail_w - 2.0).max(120.0);

    // Measure each column's natural single-line width and widest unbroken token so
    // narrow columns never squish to 40px and break words mid-word (e.g. "Work\nspace").
    let mut nat_w = vec![48.0f32; col_count];
    let mut floor_w = vec![56.0f32; col_count];
    let measure_cell = |text: &str, is_header: bool, nat: &mut f32, flr: &mut f32| {
        let col = if is_header { text_bright() } else { theme::text() };
        let mut job = build_inline_job(text, 12.0, col, is_header);
        job.wrap.max_width = f32::INFINITY;
        let galley = ui.painter().layout_job(job);
        *nat = (*nat).max(galley.size().x.ceil() + CELL_PAD_X);

        let longest_tok = text
            .split(|c: char| c.is_whitespace() || c == ',' || c == '/')
            .map(|w| w.trim_matches(|c: char| matches!(c, '`' | '*' | '_' | '~')))
            .filter(|w| !w.is_empty())
            .max_by_key(|w| w.len())
            .unwrap_or("");
        if !longest_tok.is_empty() {
            let tok_font = if is_header {
                FontId::new(12.0, FontFamily::Name("bold".into()))
            } else {
                FontId::proportional(12.0)
            };
            let tg = ui
                .painter()
                .layout_no_wrap(longest_tok.to_string(), tok_font, col);
            *flr = (*flr).max((tg.size().x.ceil() + CELL_PAD_X + 6.0).min(175.0));
        }
    };

    for c in 0..col_count {
        if let Some(h) = headers.get(c) {
            measure_cell(h, true, &mut nat_w[c], &mut floor_w[c]);
        }
        for row in rows {
            if let Some(cell) = row.get(c) {
                measure_cell(cell, false, &mut nat_w[c], &mut floor_w[c]);
            }
        }
        floor_w[c] = floor_w[c].min(nat_w[c]);
    }

    let col_widths = compute_table_col_widths(&nat_w, &floor_w, inner_w);

    ui.add_space(6.0);
    Frame::new()
        .fill(code_bg())
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(1.0, border_subtle()))
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_width(avail_w);
            egui::ScrollArea::horizontal()
                .id_salt(("assistant_table", block_idx, col_count, rows.len()))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.style_mut().visuals.faint_bg_color = Color32::from_rgb(24, 26, 33);
                    let mut row_ys: Vec<f32> = Vec::with_capacity(rows.len() + 1);
                    let grid_resp = egui::Grid::new(("assistant_md_grid", block_idx, col_count))
                        .num_columns(col_count)
                        .striped(true)
                        .spacing(Vec2::new(0.0, 0.0))
                        .min_col_width(48.0)
                        .show(ui, |ui| {
                            // Header row
                            for c in 0..col_count {
                                let text = headers.get(c).map(|s| s.as_str()).unwrap_or("");
                                let align = aligns.get(c).copied().unwrap_or(TableAlign::Left);
                                render_table_cell(ui, text, align, true, col_widths[c]);
                            }
                            ui.end_row();
                            row_ys.push(ui.cursor().min.y);

                            // Body rows
                            for (ri, row) in rows.iter().enumerate() {
                                for c in 0..col_count {
                                    let text = row.get(c).map(|s| s.as_str()).unwrap_or("");
                                    let align = aligns.get(c).copied().unwrap_or(TableAlign::Left);
                                    render_table_cell(ui, text, align, false, col_widths[c]);
                                }
                                ui.end_row();
                                if ri + 1 < rows.len() {
                                    row_ys.push(ui.cursor().min.y);
                                }
                            }
                        });

                    let rect = grid_resp.response.rect;
                    let right_x = rect.max.x.max(rect.min.x + inner_w);
                    for (idx, y) in row_ys.into_iter().enumerate() {
                        let col = if idx == 0 { composer_border() } else { border_subtle() };
                        ui.painter().line_segment(
                            [Pos2::new(rect.min.x, y), Pos2::new(right_x, y)],
                            Stroke::new(1.0, col),
                        );
                    }
                });
        });
    ui.add_space(6.0);
}

fn compute_table_col_widths(nat_w: &[f32], floor_w: &[f32], inner_w: f32) -> Vec<f32> {
    let sum_nat: f32 = nat_w.iter().sum();
    if sum_nat <= inner_w {
        return nat_w.to_vec();
    }
    let sum_floor: f32 = floor_w.iter().sum();
    if sum_floor >= inner_w {
        return floor_w.to_vec();
    }
    let rem = inner_w - sum_floor;
    let total_excess: f32 = nat_w
        .iter()
        .zip(floor_w.iter())
        .map(|(&n, &f)| (n - f).max(0.0))
        .sum();
    if total_excess <= 0.001 {
        return floor_w.to_vec();
    }
    nat_w
        .iter()
        .zip(floor_w.iter())
        .map(|(&n, &f)| {
            let ex = (n - f).max(0.0);
            (f + rem * (ex / total_excess)).floor()
        })
        .collect()
}

fn render_table_cell(
    ui: &mut egui::Ui,
    text: &str,
    align: TableAlign,
    is_header: bool,
    col_w: f32,
) {
    let color = if is_header { text_bright() } else { theme::text() };
    let text_w = (col_w - 20.0).max(36.0);
    let mut job = build_inline_job(text, 12.0, color, is_header);
    job.wrap.max_width = text_w;
    let margin = if is_header {
        Margin::symmetric(10, 7)
    } else {
        Margin::symmetric(10, 5)
    };
    Frame::new().inner_margin(margin).show(ui, |ui| {
        ui.set_width(text_w);
        let layout = match align {
            TableAlign::Left => Layout::left_to_right(Align::Min),
            TableAlign::Center => Layout::top_down(Align::Center),
            TableAlign::Right => Layout::right_to_left(Align::Min),
        };
        ui.with_layout(layout, |ui| {
            ui.add(egui::Label::new(job).wrap());
        });
    });
}

fn render_blockquote(ui: &mut egui::Ui, quote_lines: &[&str]) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let start_y = ui.cursor().min.y;
        ui.add_space(11.0);
        let inner = ui.vertical(|ui| {
            for &ql in quote_lines {
                if ql.trim().is_empty() {
                    ui.add_space(4.0);
                } else {
                    let job = build_inline_job(ql, 12.5, text_muted(), false);
                    ui.add(egui::Label::new(job).wrap());
                }
            }
        });
        let rail_x = inner.response.rect.min.x - 8.0;
        ui.painter().line_segment(
            [
                Pos2::new(rail_x, start_y + 2.0),
                Pos2::new(rail_x, inner.response.rect.max.y - 2.0),
            ],
            Stroke::new(2.5, composer_border()),
        );
    });
    ui.add_space(4.0);
}

fn render_task_item(ui: &mut egui::Ui, indent_lvl: usize, checked: bool, rest: &str) {
    let indent = (indent_lvl.min(4) as f32) * 14.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if indent > 0.0 {
            ui.add_space(indent);
        }
        let (ir, _) = ui.allocate_exact_size(Vec2::new(14.0, 18.0), Sense::hover());
        let icon_r = Rect::from_center_size(Pos2::new(ir.center().x, ir.min.y + 9.0), Vec2::splat(13.0));
        if checked {
            ti::paint(ui.painter(), icon_r, "square-check", OK_GREEN);
        } else {
            ti::paint(ui.painter(), icon_r, "square", text_muted());
        }
        let text_col = if checked { text_muted() } else { theme::text() };
        let job = build_inline_job(rest, 13.0, text_col, false);
        ui.add(egui::Label::new(job).wrap());
    });
}

fn render_bullet_item(ui: &mut egui::Ui, indent_lvl: usize, rest: &str) {
    let indent = (indent_lvl.min(4) as f32) * 14.0;
    let bullet = if indent_lvl % 2 == 0 { "•" } else { "◦" };
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(4.0 + indent);
        ui.label(RichText::new(bullet).size(13.0).color(text_muted()));
        render_inline_markdown(ui, rest);
    });
}

fn render_ordered_item(ui: &mut egui::Ui, indent_lvl: usize, num_label: &str, rest: &str) {
    let indent = (indent_lvl.min(4) as f32) * 14.0;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(2.0 + indent);
        ui.label(RichText::new(num_label).size(12.5).color(text_muted()));
        render_inline_markdown(ui, rest);
    });
}

fn render_code_block(ui: &mut egui::Ui, lang: &str, code: &str, block_idx: usize) {
    ui.add_space(5.0);
    Frame::new()
        .fill(code_bg())
        .corner_radius(CornerRadius::same(8))
        .stroke(Stroke::new(1.0, border_subtle()))
        .inner_margin(Margin::ZERO)
        .show(ui, |ui| {
            ui.set_width(ui.available_width().max(80.0));
            // Header bar
            Frame::new()
                .fill(code_header_bg())
                .corner_radius(CornerRadius {
                    nw: 8,
                    ne: 8,
                    sw: 0,
                    se: 0,
                })
                .inner_margin(Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let lbl = if lang.is_empty() { "code" } else { lang };
                        ui.label(RichText::new(lbl).size(11.0).color(text_muted()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_btn(ui, "copy", 13.0, 22.0, text_muted(), "Copy code").clicked() {
                                ui.ctx().copy_text(code.to_string());
                            }
                        });
                    });
                });
            // Code body
            Frame::new()
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    egui::ScrollArea::horizontal()
                        .id_salt(("assistant_code", block_idx, code.len()))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(code)
                                    .font(FontId::monospace(11.5))
                                    .color(Color32::from_rgb(208, 216, 232)),
                            );
                        });
                });
        });
    ui.add_space(5.0);
}

fn render_inline_markdown(ui: &mut egui::Ui, line: &str) {
    let job = build_inline_job(line, 13.0, theme::text(), false);
    ui.add(egui::Label::new(job).wrap());
}

fn build_inline_job(
    line: &str,
    size: f32,
    base_color: Color32,
    base_bold: bool,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let bold_family = FontFamily::Name("bold".into());
    let base_font = if base_bold {
        FontId::new(size, bold_family.clone())
    } else {
        FontId::proportional(size)
    };
    let normal = egui::TextFormat {
        font_id: base_font.clone(),
        color: base_color,
        ..Default::default()
    };
    let bold_fmt = egui::TextFormat {
        font_id: FontId::new(size, bold_family.clone()),
        color: text_bright(),
        ..Default::default()
    };
    let italic_fmt = egui::TextFormat {
        font_id: base_font,
        color: base_color,
        italics: true,
        ..Default::default()
    };
    let bold_italic_fmt = egui::TextFormat {
        font_id: FontId::new(size, bold_family),
        color: text_bright(),
        italics: true,
        ..Default::default()
    };
    let strike_fmt = egui::TextFormat {
        font_id: FontId::proportional(size),
        color: text_muted(),
        strikethrough: Stroke::new(1.0, text_muted()),
        ..Default::default()
    };
    let link_fmt = egui::TextFormat {
        font_id: FontId::proportional(size),
        color: theme::accent(),
        underline: Stroke::new(1.0, theme::accent()),
        ..Default::default()
    };
    let code_fmt = egui::TextFormat {
        font_id: FontId::monospace((size - 1.5).max(10.0)),
        color: Color32::from_rgb(174, 212, 255),
        background: Color32::from_rgb(34, 37, 46),
        ..Default::default()
    };

    let bytes = line.as_bytes();
    let mut i = 0;
    let mut start = 0;

    let flush = |job: &mut egui::text::LayoutJob, start: usize, end: usize| {
        if end > start {
            job.append(&line[start..end], 0.0, normal.clone());
        }
    };

    while i < bytes.len() {
        // Backslash escape for punctuation
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if matches!(
                next,
                b'\\' | b'`' | b'*' | b'_' | b'~' | b'[' | b']' | b'|' | b'#'
            ) {
                flush(&mut job, start, i);
                job.append(&line[i + 1..i + 2], 0.0, normal.clone());
                i += 2;
                start = i;
                continue;
            }
        }

        // Inline code: ``...`` or `...`
        if bytes[i] == b'`' {
            let tick_len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let delim = &line[i..i + tick_len];
            if let Some(end_rel) = line[i + tick_len..].find(delim) {
                flush(&mut job, start, i);
                let inner = line[i + tick_len..i + tick_len + end_rel].trim();
                job.append(&format!(" {inner} "), 0.0, code_fmt.clone());
                i += tick_len * 2 + end_rel;
                start = i;
                continue;
            }
        }

        // Markdown link: [label](url)
        if bytes[i] == b'[' {
            if let Some(close_br) = line[i + 1..].find("](") {
                let label_end = i + 1 + close_br;
                let url_start = label_end + 2;
                if let Some(close_paren) = line[url_start..].find(')') {
                    let label = &line[i + 1..label_end];
                    if !label.is_empty() && !label.contains('\n') {
                        flush(&mut job, start, i);
                        job.append(label, 0.0, link_fmt.clone());
                        i = url_start + close_paren + 1;
                        start = i;
                        continue;
                    }
                }
            }
        }

        // Strikethrough: ~~...~~
        if bytes[i] == b'~' && i + 1 < bytes.len() && bytes[i + 1] == b'~' {
            if let Some(end_rel) = line[i + 2..].find("~~") {
                if end_rel > 0 {
                    flush(&mut job, start, i);
                    job.append(&line[i + 2..i + 2 + end_rel], 0.0, strike_fmt.clone());
                    i += 4 + end_rel;
                    start = i;
                    continue;
                }
            }
        }

        // Bold + Italic: ***...***
        if bytes[i] == b'*'
            && i + 2 < bytes.len()
            && bytes[i + 1] == b'*'
            && bytes[i + 2] == b'*'
        {
            if let Some(end_rel) = line[i + 3..].find("***") {
                if end_rel > 0 {
                    flush(&mut job, start, i);
                    job.append(&line[i + 3..i + 3 + end_rel], 0.0, bold_italic_fmt.clone());
                    i += 6 + end_rel;
                    start = i;
                    continue;
                }
            }
        }

        // Bold: **...** or __...__
        if (bytes[i] == b'*' || bytes[i] == b'_')
            && i + 1 < bytes.len()
            && bytes[i + 1] == bytes[i]
        {
            let delim = if bytes[i] == b'*' { "**" } else { "__" };
            let prev_ok = bytes[i] == b'*'
                || i == 0
                || !bytes[i - 1].is_ascii_alphanumeric();
            if prev_ok {
                if let Some(end_rel) = line[i + 2..].find(delim) {
                    let end_pos = i + 2 + end_rel + 2;
                    let next_ok = bytes[i] == b'*'
                        || end_pos >= bytes.len()
                        || !bytes[end_pos].is_ascii_alphanumeric();
                    if end_rel > 0 && next_ok {
                        flush(&mut job, start, i);
                        job.append(&line[i + 2..i + 2 + end_rel], 0.0, bold_fmt.clone());
                        i = end_pos;
                        start = i;
                        continue;
                    }
                }
            }
        }

        // Italic: *...* or _..._ (with word-boundary check for `_` so snake_case stays intact)
        if bytes[i] == b'*' || bytes[i] == b'_' {
            let ch = bytes[i];
            let prev_ok = ch == b'*' || i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let not_space_after = i + 1 < bytes.len() && bytes[i + 1] != b' ' && bytes[i + 1] != ch;
            if prev_ok && not_space_after {
                if let Some(end_rel) = line[i + 1..].find(ch as char) {
                    let close_idx = i + 1 + end_rel;
                    let not_space_before = close_idx > i + 1 && bytes[close_idx - 1] != b' ';
                    let next_ok = ch == b'*'
                        || close_idx + 1 >= bytes.len()
                        || !bytes[close_idx + 1].is_ascii_alphanumeric();
                    if end_rel > 0 && not_space_before && next_ok {
                        flush(&mut job, start, i);
                        job.append(&line[i + 1..close_idx], 0.0, italic_fmt.clone());
                        i = close_idx + 1;
                        start = i;
                        continue;
                    }
                }
            }
        }

        i += 1;
    }

    flush(&mut job, start, line.len());
    job
}

fn format_reset_countdown(iso_utc: &str) -> Option<String> {
    if iso_utc.trim().is_empty() {
        return None;
    }
    let target = chrono::DateTime::parse_from_rfc3339(iso_utc.trim()).ok()?;
    let secs = (target.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_seconds();
    if secs <= 60 {
        return Some("Resets soon".into());
    }
    let hours = (secs + 1800) / 3600;
    if hours >= 48 {
        let days = (hours + 12) / 24;
        Some(format!("Resets in {days}d"))
    } else if hours >= 1 {
        Some(format!("Resets in {hours}h"))
    } else {
        let mins = (secs + 30) / 60;
        Some(format!("Resets in {mins}m"))
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gfm_table_cells_and_separators() {
        let aligns = parse_table_separator("| :--- | :---: | ---: |").unwrap();
        assert_eq!(
            aligns,
            vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
        );
        assert!(parse_table_separator("|---|---|---|").is_some());
        assert!(parse_table_separator("not a separator").is_none());

        let cells = split_table_cells("| `a | b` | foo \\| bar | baz |");
        assert_eq!(cells, vec!["`a | b`", "foo | bar", "baz"]);
    }

    #[test]
    fn parses_lists_headings_and_inline_styles() {
        assert_eq!(parse_heading("#### Title"), Some((4, "Title")));
        assert_eq!(parse_task_item("  - [x] Done"), Some((1, true, "Done")));
        assert_eq!(parse_bullet_item("- Item"), Some((0, "Item")));
        assert_eq!(parse_ordered_item("12. Step"), Some((0, "12.", "Step")));
        assert!(is_horizontal_rule("---"));
        assert!(!is_horizontal_rule("--"));

        // snake_case identifiers should NOT be split into italics
        let snake = build_inline_job("use my_var_name here", 13.0, theme::text(), false);
        assert_eq!(snake.sections.len(), 1);
        assert_eq!(snake.text, "use my_var_name here");

        // bold, italic, code, strike, link all parse cleanly
        let rich = build_inline_job(
            "**bold** *em* ~~old~~ `code` [docs](https://example.com)",
            13.0,
            theme::text(),
            false,
        );
        assert!(rich.text.contains("bold"));
        assert!(rich.text.contains("em"));
        assert!(rich.text.contains("old"));
        assert!(rich.text.contains(" code "));
        assert!(rich.text.contains("docs"));
        assert!(!rich.text.contains("https://example.com"));
    }

    #[test]
    fn table_col_widths_protect_narrow_columns_from_squishing() {
        // Simulates Screenshot 2: Container (nat 240, floor 135) + Contents (nat 520, floor 160) in 700px
        let widths = compute_table_col_widths(&[240.0, 520.0], &[135.0, 160.0], 700.0);
        assert!(widths[0] >= 135.0, "first column must not squish below word floor: {widths:?}");
        assert!(widths[1] >= 400.0, "wide column should receive majority of space: {widths:?}");
        assert!(widths[0] + widths[1] <= 700.0);
    }

    #[test]
    fn groups_consecutive_thoughts_and_tool_calls_across_assistant_turns() {
        let mk_tool = |id: &str| ToolCallRecord {
            id: id.into(),
            name: "get_tree".into(),
            input: serde_json::json!({}),
            thought_signature: None,
            status: ToolCallStatus::Done,
            output_preview: String::new(),
            result_content: Vec::new(),
            is_error: false,
            expanded: false,
        };
        let msgs = vec![
            super::super::ChatMessage {
                id: "u1".into(),
                role: "user".into(),
                text: "inspect".into(),
                thinking: String::new(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![],
                model_name: None,
                context_note: None,
                thinking_expanded: false,
            },
            super::super::ChatMessage {
                id: "a1".into(),
                role: "assistant".into(),
                text: "I'll inspect the place.".into(),
                thinking: String::new(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![mk_tool("t1"), mk_tool("t2")],
                model_name: None,
                context_note: None,
                thinking_expanded: false,
            },
            super::super::ChatMessage {
                id: "a2".into(),
                role: "assistant".into(),
                text: String::new(),
                thinking: "checking workspace".into(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![mk_tool("t3")],
                model_name: None,
                context_note: None,
                thinking_expanded: false,
            },
            super::super::ChatMessage {
                id: "a3".into(),
                role: "assistant".into(),
                text: "Done!".into(),
                thinking: "summarizing".into(),
                thinking_signature: None,
                thinking_blocks: Vec::new(),
                tool_calls: vec![],
                model_name: None,
                context_note: None,
                thinking_expanded: false,
            },
        ];
        let segs = build_transcript_segments("thr1", &msgs, None);
        // Expected: User, AssistantText("I'll inspect"), ActivityGroup(t1, t2, thinking, t3, thinking), AssistantText("Done!")
        assert_eq!(segs.len(), 4);
        match &segs[2] {
            TranscriptSegment::ActivityGroup { steps, .. } => assert_eq!(steps.len(), 5),
            _ => panic!("expected ActivityGroup at index 2"),
        }
    }

    #[test]
    fn paste_text_into_edit_replaces_selection_and_handles_unicode() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("test_assistant_paste_edit");
        let mut buf = "hello 🌟 world".to_string();
        // Select "🌟" (char indices 6..7)
        let mut st = egui::TextEdit::load_state(&ctx, id).unwrap_or_default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(6),
            egui::text::CCursor::new(7),
        )));
        egui::TextEdit::store_state(&ctx, id, st);

        assert!(paste_text_into_edit(&ctx, id, &mut buf, "sword\r\nscript", false));
        assert_eq!(buf, "hello sword\nscript world");

        // Single-line mode collapses newlines to spaces.
        let mut single = "prefix".to_string();
        let id2 = egui::Id::new("test_assistant_paste_single");
        assert!(paste_text_into_edit(&ctx, id2, &mut single, " a\nb", true));
        assert_eq!(single, "prefix a b");
    }

    #[test]
    fn friendly_error_text_unwraps_nested_provider_errors() {
        let anthropic = r#"Anthropic HTTP 400: {"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#;
        assert_eq!(
            friendly_error_text(anthropic),
            "Anthropic HTTP 400: Your credit balance is too low to access the Anthropic API."
        );
        let gemini = r#"Gemini HTTP 503: {"error":{"code":503,"message":"This model is currently experiencing high demand.","status":"UNAVAILABLE"}}"#;
        assert_eq!(
            friendly_error_text(gemini),
            "Gemini HTTP 503: This model is currently experiencing high demand."
        );
    }

    #[test]
    fn roblox_footer_caption_omits_ai_disclaimer_when_connected_or_signed_out() {
        assert_eq!(roblox_footer_caption(&ConnState::Connected), None);
        assert_eq!(roblox_footer_caption(&ConnState::SignedOut), None);
        assert!(roblox_footer_caption(&ConnState::Connecting).is_some());
        assert!(roblox_footer_caption(&ConnState::Disconnected).is_some());
        assert!(roblox_footer_caption(&ConnState::Error("net".into())).is_some());
    }

    #[test]
    fn composer_input_height_grows_for_wrapped_text_and_caps_at_max() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = FontId::proportional(13.0);
            let row_h = ui.fonts_mut(|f| f.row_height(&font))
                + ui.spacing().extra_text_line_spacing;
            let max_h = row_h * 5.0;

            let empty_h = estimate_composer_input_height(ui, "", font.clone(), 200.0, row_h, max_h);
            assert!((empty_h - row_h).abs() < 0.5);

            // Long single line with no `\n` must still grow beyond 1 row when wrapped.
            let wrapped = "word ".repeat(30);
            let wrapped_h =
                estimate_composer_input_height(ui, &wrapped, font.clone(), 160.0, row_h, max_h);
            assert!(wrapped_h > row_h * 1.5, "wrapped_h={wrapped_h} row_h={row_h}");
            assert!(wrapped_h <= max_h + 0.01);

            // Huge multiline input must clamp cleanly to max_h so the Stop/Send row never clips.
            let huge = "\n".repeat(40);
            let huge_h =
                estimate_composer_input_height(ui, &huge, font, 200.0, row_h, max_h);
            assert!((huge_h - max_h).abs() < 0.01);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn assistant_is_busy_while_pending_turn_after_tools() {
        let mut a = super::super::Assistant::default();
        assert!(!a.is_busy());
        a.pending_turn_after_tools = Some(("thr1".into(), 0));
        assert!(a.is_busy());
        a.cancel_active();
        assert!(!a.is_busy());
    }

    #[test]
    fn roblox_status_omits_sign_in_when_signed_in_and_omits_api_key_copy() {
        let (_, signed_out_msg) = roblox_conn_status_dot(&ConnState::SignedOut, false, false);
        assert_eq!(signed_out_msg, "Sign in to Roblox");
        assert!(!signed_out_msg.to_ascii_lowercase().contains("api key"));

        let (_, signed_in_msg) = roblox_conn_status_dot(&ConnState::SignedOut, true, true);
        assert!(!signed_in_msg.to_ascii_lowercase().contains("sign in"));

        let (_, checking_msg) = roblox_conn_status_dot(&ConnState::SignedOut, false, true);
        assert!(!checking_msg.to_ascii_lowercase().contains("sign in"));
    }

    #[test]
    fn message_actions_row_is_compact_for_both_user_and_assistant_in_tall_scroll_area() {
        let ctx = egui::Context::default();
        let mut user_actions_h = 0.0f32;
        let mut assistant_actions_h = 0.0f32;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_width(360.0);
            egui::ScrollArea::vertical()
                .min_scrolled_height(420.0)
                .max_height(420.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Even if an ancestor has tall available height, neither right-aligned
                    // (user) nor left-aligned (assistant) action rows may expand vertically.
                    ui.set_min_height(416.0);
                    render_user_bubble(ui, "Inspect the current place.", 320.0);
                    let y0 = ui.cursor().min.y;
                    render_message_actions(ui, "u:t1:0", "Inspect the current place.", true);
                    let y1 = ui.cursor().min.y;
                    user_actions_h = y1 - y0;

                    render_markdown(ui, "All done.\n\n\n");
                    let y2 = ui.cursor().min.y;
                    render_message_actions(ui, "a:t1:1", "All done.", false);
                    let y3 = ui.cursor().min.y;
                    assistant_actions_h = y3 - y2;
                });
        });
        out.textures_delta.clear();
        assert!(
            user_actions_h > 0.0 && user_actions_h < 36.0,
            "user actions row expanded vertically: {user_actions_h}dp"
        );
        assert!(
            assistant_actions_h > 0.0 && assistant_actions_h < 36.0,
            "assistant actions row expanded vertically: {assistant_actions_h}dp"
        );
    }

    #[test]
    fn expanded_plan_card_wraps_long_items_without_inflating_panel_width() {
        let ctx = egui::Context::default();
        ti::install(&ctx);
        let plan = super::super::PlanState {
            id: "plan-1".into(),
            title: "Christmas spawn decoration with a very long title".into(),
            summary: "Decorate the spawn pavilion area for Christmas, all contained in one Workspace folder for one-click cleanup.".into(),
            items: vec![
                super::super::PlanItem {
                    text: "Create the single clean-up folder Workspace.ChristmasDecorations".into(),
                    done: false,
                },
                super::super::PlanItem {
                    text: "Source and vet toolbox assets (trees, snowmen, gifts, candy canes, wreaths)".into(),
                    done: false,
                },
                super::super::PlanItem {
                    text: "Build the snow-covered ground ring around the spawn pavilion".into(),
                    done: true,
                },
                super::super::PlanItem {
                    text: "Add string lights / garlands and falling-snow FX around spawn".into(),
                    done: false,
                },
                super::super::PlanItem {
                    text: "Verify with screenshots and confirm everything lives in the folder".into(),
                    done: false,
                },
            ],
            finalized: false,
        };
        let panel_w = 310.0;
        let max_body_h = 130.0;
        let mut expanded = true;
        let mut used_rect = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let max_r = Rect::from_min_size(Pos2::ZERO, Vec2::new(panel_w, 400.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(max_r));
            child.set_max_width(panel_w);
            render_plan_card(&mut child, &plan, panel_w, max_body_h, &mut expanded, true, false);
            used_rect = child.min_rect();
        });
        out.textures_delta.clear();
        assert!(
            used_rect.width() <= panel_w + 1.0,
            "expanded plan card inflated panel width: {} > {panel_w}",
            used_rect.width()
        );
        assert!(
            used_rect.height() <= max_body_h + 90.0,
            "expanded plan card exceeded bounded height: {}",
            used_rect.height()
        );
    }

    #[test]
    fn running_activity_group_spinner_stays_within_row_bounds() {
        let ctx = egui::Context::default();
        ti::install(&ctx);
        let mut msgs = vec![super::super::ChatMessage {
            id: "a1".into(),
            role: "assistant".into(),
            text: String::new(),
            thinking: String::new(),
            thinking_signature: None,
            thinking_blocks: Vec::new(),
            tool_calls: vec![
                ToolCallRecord {
                    id: "t1".into(),
                    name: "search_asset".into(),
                    input: serde_json::json!({"query": "santa sleigh reindeer"}),
                    thought_signature: None,
                    status: ToolCallStatus::Done,
                    output_preview: "ok".into(),
                    result_content: Vec::new(),
                    is_error: false,
                    expanded: false,
                },
                ToolCallRecord {
                    id: "t2".into(),
                    name: "insert_asset".into(),
                    input: serde_json::json!({"assetId": 123, "assetName": "T4_Wreath"}),
                    thought_signature: None,
                    status: ToolCallStatus::Running,
                    output_preview: String::new(),
                    result_content: Vec::new(),
                    is_error: false,
                    expanded: false,
                },
            ],
            model_name: None,
            context_note: None,
            thinking_expanded: false,
        }];
        let steps = vec![
            ActivityStep::Tool { msg_idx: 0, tool_idx: 0 },
            ActivityStep::Tool { msg_idx: 0, tool_idx: 1 },
        ];
        let mut expanded = std::collections::HashSet::new();
        let panel_w = 280.0;
        let mut used_rect = Rect::NOTHING;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let max_r = Rect::from_min_size(Pos2::ZERO, Vec2::new(panel_w, 300.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(max_r));
            child.set_width(panel_w);
            render_activity_group(&mut child, "k1", &steps, true, &mut msgs, &mut expanded);
            used_rect = child.min_rect();
        });
        out.textures_delta.clear();
        assert!(
            used_rect.width() <= panel_w + 1.0,
            "activity group overflowed panel width: {} > {panel_w}",
            used_rect.width()
        );
    }
}

fn roblox_conn_status_dot(
    conn_state: &ConnState,
    signed_in: bool,
    checking_or_active: bool,
) -> (Color32, String) {
    match conn_state {
        ConnState::Connected => (OK_GREEN, "Connected to Roblox Assistant".into()),
        ConnState::Connecting => (theme::warn(), "Connecting to Roblox Realtime…".into()),
        ConnState::SignedOut => {
            if signed_in {
                (theme::text_dim(), "Roblox Assistant".into())
            } else if checking_or_active {
                (theme::warn(), "Connecting to Roblox Realtime…".into())
            } else {
                (theme::text_dim(), "Sign in to Roblox".into())
            }
        }
        ConnState::Disconnected => (theme::warn(), "Disconnected (reconnecting…)".into()),
        ConnState::Error(e) => (theme::error(), format!("Connection error: {e}")),
    }
}

fn estimate_composer_input_height(
    ui: &egui::Ui,
    text: &str,
    font_id: FontId,
    wrap_width: f32,
    row_h: f32,
    max_h: f32,
) -> f32 {
    let max_h = max_h.max(row_h);
    if text.is_empty() {
        return row_h;
    }
    if text.len() > 8192 {
        return max_h;
    }
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        font_id,
        Color32::WHITE,
        wrap_width.max(40.0),
    );
    job.keep_trailing_whitespace = true;
    for section in &mut job.sections {
        section.format.line_height = Some(row_h);
    }
    let h = ui.fonts_mut(|f| f.layout_job(job)).size().y;
    h.clamp(row_h, max_h)
}

fn roblox_footer_caption(state: &ConnState) -> Option<String> {
    match state {
        ConnState::Connecting => Some("Connecting to Roblox Assistant…".to_string()),
        ConnState::Disconnected => Some("Reconnecting to Roblox Assistant…".to_string()),
        ConnState::Error(_) => Some("Connection issue — check ⋯ menu".to_string()),
        ConnState::Connected | ConnState::SignedOut => None,
    }
}
