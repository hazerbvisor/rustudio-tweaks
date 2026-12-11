//! Floating toast notifications for publishing places to Roblox.
//!
//! Styled using Rustudio's active UI theme (`theme::toast_*`, automatically
//! derived from `panel` / `text` / `divider` / `select`/`accent` for built-in
//! and addon themes, with optional explicit `toast_bg`, `toast_text`,
//! `toast_action`, and `toast_border` overrides in theme TOML):
//! - Horizontally centered, `120px` above the bottom edge of the window, stacking
//!   upward with a `5px` gap (up to 8 visible toasts, newest at the bottom).
//! - Auto-dismisses after `5s` (paused while hovered so action links are easy to click);
//!   in-flight publishing toasts remain visible until publishing finishes or fails.

use std::time::Duration;

use egui::{
    vec2, Align2, Color32, CornerRadius, CursorIcon, Frame, Id, Margin, Order, RichText, Sense,
    Shadow, Stroke,
};
use rustudio_core::time::Instant;
use rustudio_engine::theme;

/// Auto-dismiss duration for completed publish toasts (`5000 ms`).
pub const AUTO_DISMISS: Duration = Duration::from_secs(5);
/// Fade-out tail at the end of [`AUTO_DISMISS`].
const FADE_OUT: Duration = Duration::from_millis(220);
/// Maximum number of stacked toasts kept visible at once.
const MAX_TOASTS: usize = 8;
/// Vertical gap between stacked toasts.
const STACK_GAP: f32 = 5.0;
/// Offset from the bottom edge of the window.
const BOTTOM_OFFSET: f32 = 120.0;

/// Active theme-derived palette for floating publish toasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToastPalette {
    pub background: Color32,
    pub border: Color32,
    pub message_text: Color32,
    pub action_text: Color32,
    pub error_dot: Color32,
    pub corner_radius: u8,
}

impl ToastPalette {
    /// Reads the live active Rustudio UI theme tokens.
    pub fn active() -> Self {
        Self {
            background: theme::toast_bg(),
            border: theme::toast_border(),
            message_text: theme::toast_text(),
            action_text: theme::toast_action(),
            error_dot: theme::error(),
            corner_radius: toast_corner_radius(theme::corner_radius_window()),
        }
    }
}

fn toast_corner_radius(window_radius: u8) -> u8 {
    if window_radius == 0 {
        0
    } else {
        window_radius.saturating_add(5).min(16)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishToastKind {
    /// Non-auto-dismissing in-flight indicator while uploading / waiting on Team Create.
    Publishing,
    /// Successful publish confirmation.
    Published,
    /// Publish failure notice.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct PublishToast {
    pub id: u64,
    pub kind: PublishToastKind,
    pub message: String,
    pub action: Option<ToastAction>,
    pub elapsed: Duration,
    last_tick: Option<Instant>,
}

/// Normalizes a place/experience name for publish toasts, falling back to `"Experience"`.
pub fn display_name(place_name: &str) -> &str {
    let trimmed = place_name.trim();
    if trimmed.is_empty() {
        "Experience"
    } else {
        trimmed
    }
}

/// Formats the publish-success toast message.
pub fn format_published_toast(place_name: &str) -> String {
    format!("\"{}\" was published to Roblox.", display_name(place_name))
}

/// Formats the in-flight publishing toast message.
pub fn format_publishing_toast(place_name: &str) -> String {
    format!("Publishing \"{}\"...", display_name(place_name))
}

/// Formats the publish-failed toast message.
pub fn format_publish_failed_toast(place_name: &str) -> String {
    format!("{} publish failed.", display_name(place_name))
}

/// Formats the save-success toast message.
pub fn format_saved_toast(place_name: &str) -> String {
    format!("\"{}\" was saved to Roblox.", display_name(place_name))
}

/// Formats the in-flight saving toast message.
pub fn format_saving_toast(place_name: &str) -> String {
    format!("Saving \"{}\"...", display_name(place_name))
}

/// Formats the save-failed toast message.
pub fn format_save_failed_toast(place_name: &str) -> String {
    format!("{} save failed.", display_name(place_name))
}

#[derive(Debug, Default)]
pub struct PublishToasts {
    next_id: u64,
    toasts: Vec<PublishToast>,
}

impl PublishToasts {
    pub fn is_empty(&self) -> bool {
        self.toasts.is_empty()
    }

    pub fn active(&self) -> &[PublishToast] {
        &self.toasts
    }

    /// Shows (or replaces) the sticky in-flight publishing toast.
    pub fn show_publishing(&mut self, place_name: &str) {
        self.clear_publishing();
        self.push(
            PublishToastKind::Publishing,
            format_publishing_toast(place_name),
            None,
        );
    }

    /// Shows (or replaces) the sticky in-flight saving toast.
    pub fn show_saving(&mut self, place_name: &str) {
        self.clear_publishing();
        self.push(
            PublishToastKind::Publishing,
            format_saving_toast(place_name),
            None,
        );
    }

    /// Dismisses any active in-flight publishing or saving toast.
    pub fn clear_publishing(&mut self) {
        self.toasts.retain(|t| t.kind != PublishToastKind::Publishing);
    }

    /// Shows the publish-success toast with an optional `"Manage experience"` Creator Hub link.
    pub fn show_published(&mut self, place_name: &str, universe_id: u64) {
        self.clear_publishing();
        self.toasts.retain(|t| t.kind != PublishToastKind::Published);
        let action = (universe_id > 0).then(|| ToastAction {
            label: "Manage experience".into(),
            url: rustudio_account::game_settings::creator_hub::configure(universe_id),
        });
        self.push(
            PublishToastKind::Published,
            format_published_toast(place_name),
            action,
        );
    }

    /// Shows the save-success toast.
    pub fn show_saved(&mut self, place_name: &str) {
        self.clear_publishing();
        self.toasts.retain(|t| t.kind != PublishToastKind::Published);
        self.push(
            PublishToastKind::Published,
            format_saved_toast(place_name),
            None,
        );
    }

    /// Shows a publish-failed toast (used when no error modal is displayed).
    pub fn show_publish_failed(&mut self, place_name: &str) {
        self.clear_publishing();
        self.toasts.retain(|t| t.kind != PublishToastKind::Failed);
        self.push(
            PublishToastKind::Failed,
            format_publish_failed_toast(place_name),
            None,
        );
    }

    /// Shows a save-failed toast (used when no error modal is displayed).
    pub fn show_save_failed(&mut self, place_name: &str) {
        self.clear_publishing();
        self.toasts.retain(|t| t.kind != PublishToastKind::Failed);
        self.push(
            PublishToastKind::Failed,
            format_save_failed_toast(place_name),
            None,
        );
    }

    fn push(&mut self, kind: PublishToastKind, message: String, action: Option<ToastAction>) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.toasts.push(PublishToast {
            id: self.next_id,
            kind,
            message,
            action,
            elapsed: Duration::ZERO,
            last_tick: Some(Instant::now()),
        });
        if self.toasts.len() > MAX_TOASTS {
            let overflow = self.toasts.len() - MAX_TOASTS;
            self.toasts.drain(0..overflow);
        }
    }

    /// Advances timers and renders active publish toasts centered above the bottom edge.
    pub fn ui(&mut self, ctx: &egui::Context) {
        if self.toasts.is_empty() {
            return;
        }
        let now = Instant::now();
        let dark = theme::is_dark();
        let palette = ToastPalette::active();
        let screen = ctx.content_rect();
        let mobile = rustudio_core::rustudio_settings::mobile_ui();
        let bottom_offset = if mobile {
            let insets = crate::android_bridge::safe_insets_dp(ctx.pixels_per_point());
            (insets[3].max(12.0) + 84.0).min((screen.height() * 0.35).max(32.0))
        } else {
            BOTTOM_OFFSET.min((screen.height() * 0.28).max(28.0))
        };
        let max_width = (screen.width() - 32.0).clamp(180.0, 620.0);

        let mut open_url: Option<String> = None;
        let mut dismiss_ids: Vec<u64> = Vec::new();
        let mut next_repaint: Option<Duration> = None;

        // Render newest at bottom, older stacked upward.
        egui::Area::new(Id::new("publish_toast_overlay"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -bottom_offset))
            .fade_in(false)
            .interactable(true)
            .show(ctx, |ui| {
                ui.set_max_width(max_width);
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing.y = STACK_GAP;
                    for toast in &mut self.toasts {
                        let auto_dismiss = toast.kind != PublishToastKind::Publishing;
                        let alpha = if auto_dismiss {
                            let rem = AUTO_DISMISS.saturating_sub(toast.elapsed);
                            if rem < FADE_OUT {
                                (rem.as_secs_f32() / FADE_OUT.as_secs_f32()).clamp(0.0, 1.0)
                            } else {
                                1.0
                            }
                        } else {
                            1.0
                        };

                        let bg = palette.background.gamma_multiply(alpha);
                        let msg_col = palette.message_text.gamma_multiply(alpha);
                        let action_col = palette.action_text.gamma_multiply(alpha);
                        let err_col = palette.error_dot.gamma_multiply(alpha);
                        let border_col = if toast.kind == PublishToastKind::Failed {
                            palette.error_dot.gamma_multiply(0.75 * alpha)
                        } else {
                            palette.border.gamma_multiply(alpha)
                        };

                        let mut link_hovered = false;
                        let frame_resp = Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(1.0, border_col))
                            .corner_radius(CornerRadius::same(palette.corner_radius))
                            .inner_margin(Margin::symmetric(16, 10))
                            .shadow(Shadow {
                                offset: [0, 4],
                                blur: 14,
                                spread: 0,
                                color: Color32::from_black_alpha(
                                    ((if dark { 115.0 } else { 55.0 }) * alpha) as u8,
                                ),
                            })
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    match toast.kind {
                                        PublishToastKind::Publishing => {
                                            ui.add(
                                                egui::Spinner::new()
                                                    .size(13.0)
                                                    .color(msg_col),
                                            );
                                        }
                                        PublishToastKind::Failed => {
                                            let (dot_rect, _) = ui.allocate_exact_size(
                                                vec2(8.0, 8.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().circle_filled(
                                                dot_rect.center(),
                                                4.0,
                                                err_col,
                                            );
                                        }
                                        PublishToastKind::Published => {}
                                    }

                                    let msg_resp = ui.add(
                                        egui::Label::new(
                                            RichText::new(&toast.message)
                                                .size(13.0)
                                                .strong()
                                                .color(msg_col),
                                        )
                                        .sense(if auto_dismiss {
                                            Sense::click()
                                        } else {
                                            Sense::hover()
                                        }),
                                    );
                                    if auto_dismiss && msg_resp.clicked() {
                                        dismiss_ids.push(toast.id);
                                    }

                                    if let Some(action) = &toast.action {
                                        let link_resp = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&action.label)
                                                        .size(13.0)
                                                        .strong()
                                                        .color(action_col),
                                                )
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .on_hover_text(&action.url);
                                        if link_resp.hovered() {
                                            link_hovered = true;
                                            // Subtle underline on hover while staying
                                            // `text-decoration: none` at rest like Studio.
                                            let y = link_resp.rect.bottom() - 1.0;
                                            ui.painter().line_segment(
                                                [
                                                    egui::pos2(link_resp.rect.left(), y),
                                                    egui::pos2(link_resp.rect.right(), y),
                                                ],
                                                Stroke::new(1.0, action_col),
                                            );
                                        }
                                        if link_resp.clicked() {
                                            open_url = Some(action.url.clone());
                                            dismiss_ids.push(toast.id);
                                        }
                                    }
                                });
                            });

                        let hovered = link_hovered
                            || frame_resp.response.hovered()
                            || frame_resp.response.contains_pointer();

                        if auto_dismiss {
                            if let Some(prev) = toast.last_tick {
                                if !hovered {
                                    toast.elapsed = toast
                                        .elapsed
                                        .saturating_add(now.saturating_duration_since(prev));
                                }
                            }
                            toast.last_tick = Some(now);
                            if toast.elapsed >= AUTO_DISMISS {
                                dismiss_ids.push(toast.id);
                            } else if !hovered {
                                let rem = AUTO_DISMISS.saturating_sub(toast.elapsed);
                                let step = if rem <= FADE_OUT {
                                    Duration::from_millis(16)
                                } else {
                                    Duration::from_millis(60).min(rem)
                                };
                                next_repaint = Some(match next_repaint {
                                    Some(cur) => cur.min(step),
                                    None => step,
                                });
                            }
                        } else {
                            // Keep spinner animating smoothly while publishing.
                            toast.last_tick = Some(now);
                            next_repaint = Some(match next_repaint {
                                Some(cur) => cur.min(Duration::from_millis(33)),
                                None => Duration::from_millis(33),
                            });
                        }
                    }
                });
            });

        if !dismiss_ids.is_empty() {
            self.toasts.retain(|t| !dismiss_ids.contains(&t.id));
            ctx.request_repaint();
        }
        if let Some(delay) = next_repaint {
            ctx.request_repaint_after(delay);
        }
        if let Some(url) = open_url {
            if cfg!(any(target_os = "android", target_os = "ios")) || cfg!(target_arch = "wasm32") {
                crate::android_bridge::open_url(&url);
            } else {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_studio_publish_toast_messages() {
        assert_eq!(
            format_published_toast("BestGame"),
            "\"BestGame\" was published to Roblox."
        );
        assert_eq!(
            format_published_toast("   "),
            "\"Experience\" was published to Roblox."
        );
        assert_eq!(
            format_publishing_toast("Lobby"),
            "Publishing \"Lobby\"..."
        );
        assert_eq!(
            format_publish_failed_toast("Lobby"),
            "Lobby publish failed."
        );
        assert_eq!(
            format_publish_failed_toast(""),
            "Experience publish failed."
        );
    }

    #[test]
    fn toast_palette_tracks_active_ui_theme_and_custom_overrides() {
        let prev = theme::palette();

        // Standard built-in / addon theme derives toast colors from its own tokens.
        let (rose_vampire, warnings) = rustudio_addons::ui_theme::UiTheme::parse_toml(
            r##"
id = "test.rose-vampire"
name = "Rose Vampire"
appearance = "dark"
[colors]
panel = "#131621"
divider = "#2c283b"
text = "#ede6ec"
accent = "#be1e3c"
select = "#e03e5c"
error = "#ff4d6a"
[metrics]
corner_radius_window = 4
"##,
            "test.rose-vampire",
            "Rose Vampire",
        )
        .unwrap();
        assert!(warnings.is_empty());
        theme::set_palette(&crate::addons::to_engine_palette(&rose_vampire));
        let p = ToastPalette::active();
        assert_eq!(p.background, Color32::from_rgb(0x13, 0x16, 0x21));
        assert_eq!(p.border, Color32::from_rgb(0x2c, 0x28, 0x3b));
        assert_eq!(p.message_text, Color32::from_rgb(0xed, 0xe6, 0xec));
        assert_eq!(p.action_text, Color32::from_rgb(0xe0, 0x3e, 0x5c));
        assert_eq!(p.error_dot, Color32::from_rgb(0xff, 0x4d, 0x6a));
        assert_eq!(p.corner_radius, 9);

        // Explicit `toast_*` TOML overrides take precedence over derived tokens.
        let (custom, warnings) = rustudio_addons::ui_theme::UiTheme::parse_toml(
            r##"
id = "test.custom-toast"
name = "Custom Toast"
appearance = "dark"
[colors]
panel = "#111111"
toast_bg = "#202838"
toast_text = "#f0f4ff"
toast_action = "#7cc4fa"
toast_border = "#3c5070"
[metrics]
corner_radius_window = 0
"##,
            "test.custom-toast",
            "Custom Toast",
        )
        .unwrap();
        assert!(warnings.is_empty());
        theme::set_palette(&crate::addons::to_engine_palette(&custom));
        let p = ToastPalette::active();
        assert_eq!(p.background, Color32::from_rgb(0x20, 0x28, 0x38));
        assert_eq!(p.border, Color32::from_rgb(0x3c, 0x50, 0x70));
        assert_eq!(p.message_text, Color32::from_rgb(0xf0, 0xf4, 0xff));
        assert_eq!(p.action_text, Color32::from_rgb(0x7c, 0xc4, 0xfa));
        assert_eq!(p.corner_radius, 0);

        theme::set_palette(&prev);
    }

    #[test]
    fn publishing_transitions_to_published_with_manage_experience_link() {
        let mut toasts = PublishToasts::default();
        toasts.show_publishing("MyPlace");
        assert_eq!(toasts.active().len(), 1);
        assert_eq!(toasts.active()[0].kind, PublishToastKind::Publishing);
        assert!(toasts.active()[0].action.is_none());

        toasts.show_published("MyPlace", 123456);
        assert_eq!(toasts.active().len(), 1);
        let t = &toasts.active()[0];
        assert_eq!(t.kind, PublishToastKind::Published);
        assert_eq!(t.message, "\"MyPlace\" was published to Roblox.");
        let action = t.action.as_ref().expect("manage experience action");
        assert_eq!(action.label, "Manage experience");
        assert_eq!(
            action.url,
            "https://create.roblox.com/dashboard/creations/experiences/123456/configure"
        );
    }

    fn find_rect_with_fill(shapes: &[egui::epaint::ClippedShape], fill: Color32) -> Option<egui::Rect> {
        fn walk(shape: &egui::epaint::Shape, fill: Color32) -> Option<egui::Rect> {
            match shape {
                egui::epaint::Shape::Rect(r) if r.fill == fill => Some(r.rect),
                egui::epaint::Shape::Vec(v) => v.iter().find_map(|s| walk(s, fill)),
                _ => None,
            }
        }
        shapes.iter().find_map(|cs| walk(&cs.shape, fill))
    }

    #[test]
    fn published_toast_auto_dismisses_after_five_seconds_but_publishing_stays() {
        let ctx = egui::Context::default();
        let mut toasts = PublishToasts::default();
        toasts.show_publishing("Lobby");
        toasts.toasts[0].elapsed = AUTO_DISMISS + Duration::from_secs(10);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            toasts.ui(ui.ctx());
        });
        out.textures_delta.clear();
        assert_eq!(
            toasts.active().len(),
            1,
            "in-flight publishing toast must stay visible until finished"
        );

        toasts.show_published("Lobby", 42);
        toasts.toasts[0].elapsed = AUTO_DISMISS - Duration::from_millis(500);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
            ..Default::default()
        };
        // Two frames so egui's Area sizing settles to the fitted content size.
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            toasts.ui(ui.ctx());
        });
        out.textures_delta.clear();
        let mut out = ctx.run_ui(raw, |ui| {
            toasts.ui(ui.ctx());
        });
        let pill_rect = find_rect_with_fill(&out.shapes, ToastPalette::active().background);
        out.textures_delta.clear();
        let pill_rect = pill_rect.expect("toast pill rect painted");
        assert!(
            pill_rect.width() < 520.0,
            "pill should hug text content tightly, got width {}",
            pill_rect.width()
        );
        assert!(
            (pill_rect.center().x - 640.0).abs() < 2.0,
            "pill should be horizontally centered at x=640, got center {}",
            pill_rect.center().x
        );
        assert!(
            (pill_rect.bottom() - (720.0 - BOTTOM_OFFSET)).abs() < 2.0,
            "pill bottom should sit 120px above bottom edge (y=600), got {}",
            pill_rect.bottom()
        );
        assert_eq!(
            toasts.active().len(),
            1,
            "published toast stays visible before 5s"
        );

        toasts.toasts[0].elapsed = AUTO_DISMISS;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            toasts.ui(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(
            toasts.is_empty(),
            "published toast auto-dismisses after 5s"
        );
    }

    #[test]
    fn saving_and_saved_toasts_replace_each_other_and_clear() {
        let mut toasts = PublishToasts::default();
        toasts.show_saving("MyPlace");
        assert_eq!(toasts.active().len(), 1);
        assert_eq!(toasts.active()[0].kind, PublishToastKind::Publishing);
        assert_eq!(toasts.active()[0].message, "Saving \"MyPlace\"...");

        toasts.show_saved("MyPlace");
        assert_eq!(toasts.active().len(), 1);
        assert_eq!(toasts.active()[0].kind, PublishToastKind::Published);
        assert_eq!(toasts.active()[0].message, "\"MyPlace\" was saved to Roblox.");
        assert!(toasts.active()[0].action.is_none());

        toasts.show_saving("MyPlace");
        toasts.show_save_failed("MyPlace");
        assert!(toasts.active().iter().all(|t| t.kind != PublishToastKind::Publishing));
        assert!(toasts.active().iter().any(|t| t.kind == PublishToastKind::Failed && t.message == "MyPlace save failed."));
    }
}
