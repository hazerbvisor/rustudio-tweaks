//! Animated 3-step First-Run Setup Wizard:
//!   Step 1: App Theme (6 live-previewed palettes)
//!   Step 2: Interface Layout (Mobile Touch vs Desktop Studio + Graphics + Haptics)
//!   Step 3: Sign in to Roblox (Quick Browser Login / Cookie / Skip)
//!
//! Transitions between steps with a smooth horizontal slide + opacity ease and
//! an animated segmented progress indicator.

use egui::{Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rustudio_core::time::Instant;
use rustudio_engine::theme;

use crate::android_bridge::{self, HapticKind};
use crate::app::Editor;

const STEP_COUNT: usize = 3;
const TRANS_SECS: f32 = 0.28;
const INTRO_SECS: f32 = 0.34;

#[derive(Clone)]
struct WizardAnim {
    step: usize,
    slide_dir: f32,
    trans_started: Instant,
    intro_started: Instant,
    progress_anim: f32,
    show_cookie: bool,
    last_frame: Instant,
}

impl Default for WizardAnim {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            step: 0,
            slide_dir: 1.0,
            trans_started: now,
            intro_started: now,
            progress_anim: 0.0,
            show_cookie: false,
            last_frame: now,
        }
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Active graphics preset inferred from `rustudio_settings`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PerfPreset {
    Auto,
    Battery,
    High,
}

impl PerfPreset {
    fn current() -> Self {
        let q = rustudio_core::rustudio_settings::performance_value("quality");
        let detail = rustudio_core::rustudio_settings::performance_value("detail");
        let res = rustudio_core::rustudio_settings::performance_value("resolution");
        if q == "automatic" {
            Self::Auto
        } else if detail == "low" || res == "50" {
            Self::Battery
        } else {
            Self::High
        }
    }

    fn apply(self) {
        let q_def = if cfg!(target_os = "ios") {
            "manual"
        } else if rustudio_core::rustudio_settings::weak_gpu() {
            "automatic"
        } else {
            "manual"
        };
        let sh_def = if cfg!(any(target_os = "ios", target_os = "android")) { "reduced" } else { "full" };
        let ssao_def = if cfg!(any(target_os = "ios", target_os = "android")) { "off" } else { "on" };
        let gr_def = if cfg!(any(target_os = "ios", target_os = "android")) { "reduced" } else { "full" };
        let res_def = if cfg!(target_os = "android") {
            "50"
        } else if cfg!(target_os = "ios") {
            "75"
        } else {
            "100"
        };
        match self {
            Self::Auto => {
                rustudio_core::rustudio_settings::set_choice("quality", "automatic", q_def);
                rustudio_core::rustudio_settings::set_choice("resolution", res_def, res_def);
                rustudio_core::rustudio_settings::set_choice("shadows", sh_def, sh_def);
                rustudio_core::rustudio_settings::set_choice("ssao", ssao_def, ssao_def);
                rustudio_core::rustudio_settings::set_choice("grass", gr_def, gr_def);
            }
            Self::Battery => {
                rustudio_core::rustudio_settings::set_choice("quality", "manual", q_def);
                rustudio_core::rustudio_settings::set_choice("detail", "low", "high");
                rustudio_core::rustudio_settings::set_choice("resolution", "50", res_def);
                rustudio_core::rustudio_settings::set_choice("shadows", "off", sh_def);
                rustudio_core::rustudio_settings::set_choice("ssao", "off", ssao_def);
                rustudio_core::rustudio_settings::set_choice("grass", "off", gr_def);
            }
            Self::High => {
                rustudio_core::rustudio_settings::set_choice("quality", "manual", q_def);
                rustudio_core::rustudio_settings::set_choice("detail", "high", "high");
                rustudio_core::rustudio_settings::set_choice("resolution", "100", res_def);
                rustudio_core::rustudio_settings::set_choice("shadows", "reduced", sh_def);
                rustudio_core::rustudio_settings::set_choice("ssao", "off", ssao_def);
                rustudio_core::rustudio_settings::set_choice("grass", "reduced", gr_def);
            }
        }
        rustudio_core::rustudio_settings::flush();
    }
}

impl Editor {
    /// Renders the animated 3-step Setup Wizard when `self.ui.setup_open` is
    /// true. Returns `true` when it owns the frame.
    pub fn setup_screen_ui(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.ui.setup_open {
            return false;
        }
        let ctx = ui.ctx().clone();
        let state_id = egui::Id::new("rustudio_setup_wizard_anim");
        let mut anim = ctx
            .data(|d| d.get_temp::<WizardAnim>(state_id))
            .unwrap_or_default();

        let now = Instant::now();
        let dt = now.duration_since(anim.last_frame).as_secs_f32().clamp(0.001, 0.05);
        anim.last_frame = now;

        // Smoothly damp progress indicator toward current step.
        let target_p = anim.step as f32;
        let p_diff = target_p - anim.progress_anim;
        let mut animating = false;
        if p_diff.abs() > 0.003 {
            anim.progress_anim += p_diff * (1.0 - (-16.0 * dt).exp());
            animating = true;
        } else {
            anim.progress_anim = target_p;
        }

        let intro_raw = (now.duration_since(anim.intro_started).as_secs_f32() / INTRO_SECS).clamp(0.0, 1.0);
        let intro_ease = ease_out_cubic(intro_raw);
        if intro_raw < 1.0 {
            animating = true;
        }

        let trans_raw = (now.duration_since(anim.trans_started).as_secs_f32() / TRANS_SECS).clamp(0.0, 1.0);
        let trans_ease = ease_out_cubic(trans_raw);
        if trans_raw < 1.0 {
            animating = true;
        }

        // Keep account session / avatar heads ticking on Step 3.
        if anim.step == 2 {
            self.game.account.heads(&ctx);
            if self.game.account.take_changed() {
                self.cloud.forget_lists();
                self.start.forget_lists();
            }
            if self.game.account.busy() || self.game.account.quick.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }

        let screen = ctx.content_rect();
        let touch = rustudio_core::rustudio_settings::touch_device()
            || cfg!(any(target_os = "android", target_os = "ios"));
        let insets = if touch {
            android_bridge::safe_insets_for(&ctx)
        } else {
            [0.0; 4]
        };

        let mut finish = false;
        let mut jump_to: Option<usize> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg()).inner_margin(egui::Margin::ZERO))
            .show(ui, |ui| {
                // Smooth multi-ring radial ambient glow matching the active theme's accent.
                let bg_p = ui.painter();
                let glow_center = Pos2::new(screen.center().x, screen.min.y + insets[1] + 150.0);
                let glow_r = screen.width().min(screen.height()) * 0.72;
                let rings = 22usize;
                for i in 0..rings {
                    let t = (i as f32 + 1.0) / rings as f32; // 0..1 small -> large
                    let radius = glow_r * (0.12 + 0.88 * t);
                    let falloff = (1.0 - t * 0.75).max(0.15);
                    let alpha = 0.0085 * falloff * intro_ease;
                    bg_p.circle_filled(glow_center, radius, theme::accent().gamma_multiply(alpha));
                }

                let top_pad = (insets[1] + 22.0).max(24.0);
                let bot_pad = (insets[3] + 22.0).max(24.0);
                let side_pad = (insets[0].max(insets[2]) + 16.0).max(16.0);
                let avail_w = (screen.width() - side_pad * 2.0).max(260.0);
                let card_w = avail_w.min(480.0);
                let compact = card_w < 380.0;
                let pad_x = if compact { 18 } else { 26 };
                let pad_y = if compact { 18 } else { 24 };
                let inner_w = card_w - pad_x as f32 * 2.0;

                // Vertically center the card when screen has breathing room.
                let est_card_h = 520.0_f32;
                let extra_top = ((screen.height() - top_pad - bot_pad - est_card_h) * 0.42).max(0.0);
                let intro_y_shift = (1.0 - intro_ease) * 18.0;

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.multiply_opacity(intro_ease);
                        ui.add_space(top_pad + extra_top + intro_y_shift);
                        ui.horizontal(|ui| {
                            let margin = ((ui.available_width() - card_w) * 0.5).max(side_pad);
                            ui.add_space(margin);
                            egui::Frame::new()
                                .fill(theme::panel())
                                .stroke(Stroke::new(1.0, theme::divider()))
                                .corner_radius(CornerRadius::same(18))
                                .shadow(egui::Shadow {
                                    offset: [0, 10],
                                    blur: 28,
                                    spread: 0,
                                    color: Color32::from_black_alpha(if theme::is_dark() { 110 } else { 32 }),
                                })
                                .inner_margin(egui::Margin::symmetric(pad_x, pad_y))
                                .show(ui, |ui| {
                                    ui.vertical(|ui| {
                                        ui.set_width(inner_w);
                                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                                        // Top chrome: animated step progress pills + Skip (centered on one baseline)
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(inner_w, 26.0),
                                            Layout::left_to_right(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format!("STEP {} OF {}", anim.step + 1, STEP_COUNT))
                                                        .size(10.5)
                                                        .strong()
                                                        .color(theme::accent()),
                                                );
                                                ui.add_space(6.0);
                                                if let Some(clicked_step) =
                                                    step_pills(ui, anim.step, anim.progress_anim)
                                                {
                                                    if clicked_step != anim.step {
                                                        jump_to = Some(clicked_step);
                                                    }
                                                }
                                                if anim.step + 1 < STEP_COUNT {
                                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                        let skip = egui::Button::new(
                                                            RichText::new("Skip").size(12.5).color(theme::text_dim()),
                                                        )
                                                        .fill(Color32::TRANSPARENT)
                                                        .min_size(Vec2::new(40.0, 26.0));
                                                        if ui.add(skip).clicked() {
                                                            android_bridge::haptic(HapticKind::Tick);
                                                            finish = true;
                                                        }
                                                    });
                                                }
                                            },
                                        );

                                        ui.add_space(2.0);

                                        // Animated sliding & cross-fading step body
                                        let slide_offset = (1.0 - trans_ease) * 34.0 * anim.slide_dir;
                                        let step_opacity = (0.15 + 0.85 * trans_ease).clamp(0.0, 1.0);
                                        let body_start = ui.cursor().min;
                                        let clip = Rect::from_min_size(
                                            Pos2::new(body_start.x - 4.0, body_start.y - 4.0),
                                            Vec2::new(inner_w + 8.0, 1200.0),
                                        );
                                        ui.scope_builder(
                                            egui::UiBuilder::new().max_rect(
                                                Rect::from_min_size(
                                                    Pos2::new(body_start.x + slide_offset, body_start.y),
                                                    Vec2::new(inner_w, 1200.0),
                                                ),
                                            ),
                                            |ui| {
                                                ui.set_clip_rect(clip.intersect(ui.clip_rect()));
                                                ui.multiply_opacity(step_opacity);
                                                ui.set_width(inner_w);
                                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);

                                                match anim.step {
                                                    0 => self.setup_step_theme(ui, &ctx, inner_w, compact),
                                                    1 => self.setup_step_layout(ui, inner_w, compact, touch),
                                                    _ => self.setup_step_account(
                                                        ui,
                                                        inner_w,
                                                        touch,
                                                        &mut anim.show_cookie,
                                                    ),
                                                }
                                            },
                                        );

                                        ui.add_space(8.0);
                                        ui.separator();
                                        ui.add_space(6.0);

                                        // Anchored footer navigation bar
                                        let signed_in = self.game.account.signed_in();
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            let gap = 10.0;
                                            let back_w = if anim.step > 0 {
                                                (inner_w * 0.33).clamp(96.0, 128.0)
                                            } else {
                                                0.0
                                            };
                                            if anim.step > 0
                                                && wizard_button(
                                                    ui,
                                                    back_w,
                                                    42.0,
                                                    "Back",
                                                    Some("chevron-left"),
                                                    None,
                                                    false,
                                                    true,
                                                )
                                            {
                                                android_bridge::haptic(HapticKind::Tick);
                                                jump_to = Some(anim.step - 1);
                                            }
                                            let (cta_label, trailing_icon, is_primary) = match anim.step {
                                                0 | 1 => ("Next", Some("chevron-right"), true),
                                                _ if signed_in => ("Start Building", Some("chevron-right"), true),
                                                _ => ("Skip for now", None, false),
                                            };
                                            let cta_w = if anim.step == 0 {
                                                inner_w
                                            } else {
                                                (inner_w - back_w - gap).max(120.0)
                                            };
                                            if wizard_button(
                                                ui,
                                                cta_w,
                                                42.0,
                                                cta_label,
                                                None,
                                                trailing_icon,
                                                is_primary,
                                                true,
                                            ) {
                                                android_bridge::haptic(HapticKind::Click);
                                                if anim.step + 1 < STEP_COUNT {
                                                    jump_to = Some(anim.step + 1);
                                                } else {
                                                    finish = true;
                                                }
                                            }
                                        });
                                    });
                                });
                        });
                        ui.add_space(bot_pad);
                    });
            });

        if let Some(next_step) = jump_to {
            let clamped = next_step.min(STEP_COUNT - 1);
            if clamped != anim.step {
                anim.slide_dir = if clamped > anim.step { 1.0 } else { -1.0 };
                anim.step = clamped;
                anim.trans_started = Instant::now();
                animating = true;
            }
        }

        if finish {
            self.ui.setup_open = false;
            ctx.data_mut(|d| d.remove::<WizardAnim>(state_id));
            rustudio_core::rustudio_settings::set_setup_done(true);
            ctx.request_repaint();
        } else {
            ctx.data_mut(|d| d.insert_temp(state_id, anim));
            if animating {
                ctx.request_repaint();
            }
        }
        true
    }

    /// Step 1: App Theme picker with live-preview swatches.
    fn setup_step_theme(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, inner_w: f32, compact: bool) {
        step_hero(
            ui,
            inner_w,
            HeroIcon::Logo,
            "Choose your theme",
            "Live-previewed right here. Switch anytime in Settings.",
        );
        ui.add_space(4.0);

        let swatches = crate::addons::ui_theme_swatches();
        let active_theme = crate::addons::active_ui_theme_id();
        let cols: usize = if compact { 2 } else { 3 };
        let gap = 10.0;
        let tile_w = ((inner_w - gap * (cols as f32 - 1.0)) / cols as f32).floor();
        let tile_h = 76.0;
        for row in swatches.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for sw in row {
                    let selected = sw.id == active_theme;
                    if theme_swatch_card(ui, tile_w, tile_h, sw, selected) {
                        android_bridge::haptic(HapticKind::Tick);
                        if crate::addons::select_ui_theme(&sw.id) {
                            theme::apply(ctx);
                            rustudio_core::rustudio_settings::flush();
                        }
                    }
                }
            });
        }
    }

    /// Step 2: Interface Layout (Mobile Touch vs Desktop Studio) + Performance + Haptics.
    fn setup_step_layout(&mut self, ui: &mut egui::Ui, inner_w: f32, compact: bool, touch: bool) {
        step_hero(
            ui,
            inner_w,
            HeroIcon::Glyph("layout-dashboard"),
            "Pick your layout",
            "Choose touch-first controls or the full classic Studio workspace.",
        );
        ui.add_space(4.0);

        let is_mobile_ui = rustudio_core::rustudio_settings::mobile_ui();
        let default_mobile = rustudio_core::rustudio_settings::default_mobile_ui();
        let gap = 10.0;
        let layout_w = ((inner_w - gap) * 0.5).floor();
        let layout_h = if compact { 140.0 } else { 148.0 };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            if layout_card(
                ui,
                layout_w,
                layout_h,
                "Mobile Touch",
                "Thumb drawers & floating tools",
                default_mobile,
                true,
                is_mobile_ui,
            ) {
                android_bridge::haptic(HapticKind::Click);
                rustudio_core::rustudio_settings::set_mobile_ui(true);
            }
            if layout_card(
                ui,
                layout_w,
                layout_h,
                "Desktop Studio",
                "Full ribbon & docked panels",
                !default_mobile,
                false,
                !is_mobile_ui,
            ) {
                android_bridge::haptic(HapticKind::Click);
                rustudio_core::rustudio_settings::set_mobile_ui(false);
            }
        });

        ui.add_space(4.0);
        ui.label(RichText::new("GRAPHICS PRESET").size(10.5).strong().color(theme::text_dim()));
        let cur_perf = PerfPreset::current();
        let p_w = ((inner_w - gap * 2.0) / 3.0).floor();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (preset, title, sub) in [
                (PerfPreset::Auto, "Auto", "Balanced FPS"),
                (PerfPreset::Battery, "Battery", "Low / 50%"),
                (PerfPreset::High, "High", "Sharp / 100%"),
            ] {
                if perf_pill(ui, p_w, 46.0, title, sub, cur_perf == preset) {
                    android_bridge::haptic(HapticKind::Tick);
                    preset.apply();
                }
            }
        });

        if touch {
            ui.add_space(2.0);
            let toggled = toggle_row(
                ui,
                inner_w,
                "Vibration / Haptic Feedback",
                "Subtle buzz on taps & long-presses",
                &mut self.mobile_ui.layout.haptics_enabled,
            );
            if toggled {
                let on = self.mobile_ui.layout.haptics_enabled;
                android_bridge::set_haptics_enabled(on);
                android_bridge::save_mobile_layout(&self.mobile_ui.layout);
                if on {
                    android_bridge::haptic(HapticKind::Tick);
                }
            }
        }
    }

    /// Step 3: Integrated Roblox Sign-In (Quick Browser Login or Cookie).
    fn setup_step_account(
        &mut self,
        ui: &mut egui::Ui,
        inner_w: f32,
        touch: bool,
        show_cookie: &mut bool,
    ) {
        let signed = self.game.account.signed_in();
        let accounts = self.game.account.accounts();
        let me = self
            .game
            .account
            .active_id()
            .and_then(|id| accounts.iter().find(|x| x.id == id).cloned());

        if signed {
            step_hero(
                ui,
                inner_w,
                HeroIcon::Glyph("circle-check"),
                "You're signed in!",
                "Your Roblox places, plugins, and publishing are ready.",
            );
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(theme::panel_alt())
                .stroke(Stroke::new(1.5, theme::success().gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(inner_w - 28.0);
                    ui.horizontal(|ui| {
                        if let Some(m) = &me {
                            self.game.account.head_widget(ui, m.id, &m.name, 52.0);
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.add_space(4.0);
                                let display = if m.display_name.is_empty() { &m.name } else { &m.display_name };
                                ui.label(RichText::new(display).size(16.0).strong().color(theme::text()));
                                ui.label(RichText::new(format!("@{}", m.name)).size(12.5).color(theme::text_dim()));
                            });
                        }
                    });
                });
            return;
        }

        step_hero(
            ui,
            inner_w,
            HeroIcon::Glyph("user"),
            "Sign in to Roblox",
            "Open your cloud places, publish models, and join Team Create.",
        );
        ui.add_space(2.0);

        // Quick perk chips
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            for (icon, label) in [
                ("cloud", "Cloud Places"),
                ("upload", "Publish Models"),
                ("users", "Team Create"),
            ] {
                egui::Frame::new()
                    .fill(theme::panel_alt())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(20))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                            rustudio_engine::ti::paint(ui.painter(), ir, icon, theme::accent());
                            ui.label(RichText::new(label).size(11.5).color(theme::text_dim()));
                        });
                    });
            }
        });

        ui.add_space(4.0);

        let a = &mut self.game.account;
        if let Some(q) = &mut a.quick {
            let code = q.code.lock().unwrap().clone();
            let note = q.note.lock().unwrap().clone();
            let mut cancel_quick = false;
            egui::Frame::new()
                .fill(theme::panel_alt())
                .stroke(Stroke::new(1.5, theme::accent().gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(egui::Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(inner_w - 28.0);
                    ui.vertical_centered(|ui| {
                        match &code {
                            Some(c) => {
                                ui.label(
                                    RichText::new("Enter this code on roblox.com")
                                        .size(12.0)
                                        .color(theme::text_dim()),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(c)
                                        .size(28.0)
                                        .monospace()
                                        .strong()
                                        .color(theme::text()),
                                );
                                ui.add_space(8.0);
                                let btn_w = ((inner_w - 40.0) * 0.5).max(108.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new("Copy Code").size(12.5).color(theme::text()))
                                                .fill(theme::panel())
                                                .stroke(Stroke::new(1.0, theme::divider()))
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(Vec2::new(btn_w, 34.0)),
                                        )
                                        .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Tick);
                                        android_bridge::clipboard_set(c);
                                        ui.ctx().copy_text(c.clone());
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new("Open Roblox ↗").size(12.5).strong().color(Color32::WHITE))
                                                .fill(theme::accent())
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(Vec2::new(btn_w, 34.0)),
                                        )
                                        .clicked()
                                    {
                                        android_bridge::haptic(HapticKind::Click);
                                        android_bridge::clipboard_set(c);
                                        ui.ctx().copy_text(c.clone());
                                        if cfg!(any(target_os = "android", target_os = "ios")) || cfg!(target_arch = "wasm32") {
                                            android_bridge::open_url(rustudio_account::quick_login::CONFIRM_URL);
                                        } else {
                                            ui.ctx().open_url(egui::OpenUrl::new_tab(rustudio_account::quick_login::CONFIRM_URL));
                                        }
                                    }
                                });
                            }
                            None => {
                                ui.add_space(6.0);
                                ui.add(egui::Spinner::new().size(18.0).color(theme::accent()));
                                ui.add_space(4.0);
                            }
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new(note).size(11.5).color(theme::text_dim()));
                        ui.add_space(4.0);
                        if ui
                            .add(egui::Button::new(RichText::new("Cancel").size(11.5).color(theme::text_dim())).fill(Color32::TRANSPARENT))
                            .clicked()
                        {
                            cancel_quick = true;
                        }
                    });
                });
            if let Some(c) = &code {
                if !q.opened {
                    q.opened = true;
                    if touch || cfg!(target_arch = "wasm32") {
                        android_bridge::clipboard_set(c);
                    } else {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(rustudio_account::quick_login::CONFIRM_URL));
                    }
                }
            }
            if cancel_quick {
                q.cancel();
                a.quick = None;
            }
        } else {
            if wizard_button(
                ui,
                inner_w,
                44.0,
                "Sign in with Browser",
                Some("world"),
                None,
                true,
                !a.busy(),
            ) {
                android_bridge::haptic(HapticKind::Click);
                a.browser_sign_in();
            }
            ui.vertical_centered(|ui| {
                ui.add_space(2.0);
                ui.label(
                    RichText::new("Quick 6-digit code in your browser — no password typed in Rustudio.")
                        .size(11.5)
                        .color(theme::text_dim()),
                );
                ui.add_space(6.0);
                let toggle_txt = if *show_cookie {
                    "Hide cookie sign-in"
                } else {
                    "Or sign in with .ROBLOSECURITY cookie…"
                };
                if ui
                    .add(egui::Button::new(RichText::new(toggle_txt).size(12.0).color(theme::accent())).frame(false))
                    .clicked()
                {
                    *show_cookie = !*show_cookie;
                }
            });
            if *show_cookie {
                egui::Frame::new()
                    .fill(theme::panel_alt())
                    .stroke(Stroke::new(1.0, theme::divider()))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(inner_w - 20.0);
                        ui.horizontal(|ui| {
                            let paste_w = if touch { 54.0 } else { 0.0 };
                            let field_w = (ui.available_width() - paste_w - 76.0).max(110.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut a.cookie_input)
                                    .password(true)
                                    .hint_text("Paste .ROBLOSECURITY")
                                    .desired_width(field_w),
                            );
                            if touch && ui.add_sized([50.0, 28.0], egui::Button::new("Paste")).clicked() {
                                if let Some(clip) = android_bridge::clipboard_get() {
                                    if !clip.trim().is_empty() {
                                        a.cookie_input = clip.trim().to_string();
                                    }
                                }
                            }
                            let ready = !a.busy() && !a.cookie_input.trim().is_empty();
                            if ui
                                .add_enabled(
                                    ready,
                                    egui::Button::new(RichText::new("Sign in").color(Color32::WHITE))
                                        .fill(theme::accent())
                                        .min_size(Vec2::new(66.0, 28.0)),
                                )
                                .clicked()
                            {
                                a.add_account();
                            }
                        });
                        if let Some(err) = &a.add_error {
                            ui.add_space(4.0);
                            ui.label(RichText::new(err).size(11.5).color(theme::error()));
                        }
                    });
            }
        }
    }
}

enum HeroIcon {
    Logo,
    Glyph(&'static str),
}

fn step_hero(ui: &mut egui::Ui, inner_w: f32, icon: HeroIcon, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.set_width(inner_w);
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.horizontal(|ui| {
            let (plate, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
            let p = ui.painter();
            p.circle_filled(plate.center(), 22.0, theme::accent().gamma_multiply(0.14));
            p.circle_stroke(plate.center(), 22.0, Stroke::new(1.0, theme::accent().gamma_multiply(0.32)));
            match icon {
                HeroIcon::Logo => {
                    ui.put(plate.shrink(5.0), |ui: &mut egui::Ui| {
                        crate::icons::logo(ui, 34.0);
                        ui.response()
                    });
                }
                HeroIcon::Glyph(g) => {
                    rustudio_engine::ti::paint(p, plate.shrink(11.0), g, theme::accent());
                }
            }
            ui.add_space(6.0);
            let txt_w = (inner_w - 58.0).max(140.0);
            ui.allocate_ui_with_layout(Vec2::new(txt_w, 44.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(title).size(19.0).strong().color(theme::text()));
                ui.label(RichText::new(subtitle).size(12.0).color(theme::text_dim()));
            });
        });
    });
}

/// Renders the animated morphing step progress pills and returns a clicked step index.
fn step_pills(ui: &mut egui::Ui, active: usize, progress_anim: f32) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for i in 0..STEP_COUNT {
            let dist = (progress_anim - i as f32).abs().clamp(0.0, 1.0);
            let focus = 1.0 - dist; // 1.0 when active, 0.0 when inactive
            let w = 8.0 + 18.0 * focus;
            let h = 6.0;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 16.0), Sense::click());
            let pill = Rect::from_center_size(rect.center(), Vec2::new(w, h));
            let col = if i < active {
                theme::accent().gamma_multiply(0.55)
            } else if focus > 0.05 {
                let a = theme::accent();
                let b = theme::divider();
                Color32::from_rgb(
                    (b.r() as f32 + (a.r() as f32 - b.r() as f32) * focus) as u8,
                    (b.g() as f32 + (a.g() as f32 - b.g() as f32) * focus) as u8,
                    (b.b() as f32 + (a.b() as f32 - b.b() as f32) * focus) as u8,
                )
            } else {
                theme::divider()
            };
            ui.painter().rect_filled(pill, 3.0, col);
            if resp.clicked() {
                clicked = Some(i);
            }
        }
    });
    clicked
}

fn theme_swatch_card(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    sw: &crate::addons::UiThemeSwatch,
    selected: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let sel_t = ui.ctx().animate_bool_with_time(resp.id.with("sel"), selected, 0.16);
    let p = ui.painter();

    let border_col = if sel_t > 0.05 {
        theme::accent().gamma_multiply(0.45 + 0.55 * sel_t)
    } else if resp.hovered() {
        theme::text_dim()
    } else {
        theme::divider()
    };
    p.rect_filled(rect, 11.0, theme::panel_alt());
    p.rect_stroke(rect, 11.0, Stroke::new(1.0 + sel_t, border_col), egui::StrokeKind::Inside);

    // Rich mini-IDE preview strip
    let prev = Rect::from_min_max(
        rect.min + Vec2::new(6.0, 6.0),
        Pos2::new(rect.max.x - 6.0, rect.min.y + 46.0),
    );
    p.rect_filled(prev, 6.0, sw.bg);
    // Mini top bar
    let top = Rect::from_min_max(prev.min, Pos2::new(prev.max.x, prev.min.y + 9.0));
    p.rect_filled(top, CornerRadius { nw: 6, ne: 6, sw: 0, se: 0 }, sw.panel);
    // Mini sidebar
    let side = Rect::from_min_max(
        Pos2::new(prev.min.x, top.max.y),
        Pos2::new(prev.min.x + prev.width() * 0.28, prev.max.y),
    );
    p.rect_filled(side, CornerRadius { nw: 0, ne: 0, sw: 6, se: 0 }, sw.panel.gamma_multiply(0.88));
    // Mini accent pill + two content bars
    let pill = Rect::from_min_size(
        Pos2::new(side.max.x + 7.0, top.max.y + 7.0),
        Vec2::new((prev.width() * 0.34).min(38.0), 6.0),
    );
    p.rect_filled(pill, 3.0, sw.accent);
    let line1 = Rect::from_min_size(
        Pos2::new(side.max.x + 7.0, top.max.y + 17.0),
        Vec2::new((prev.width() * 0.48).min(56.0), 3.5),
    );
    p.rect_filled(line1, 2.0, sw.text.gamma_multiply(0.55));
    let line2 = Rect::from_min_size(
        Pos2::new(side.max.x + 7.0, top.max.y + 23.0),
        Vec2::new((prev.width() * 0.30).min(34.0), 3.5),
    );
    p.rect_filled(line2, 2.0, sw.text.gamma_multiply(0.32));
    p.rect_stroke(prev, 6.0, Stroke::new(0.75, theme::divider()), egui::StrokeKind::Inside);

    // Label + animated checkmark badge
    p.text(
        Pos2::new(rect.min.x + 9.0, rect.max.y - 15.0),
        Align2::LEFT_CENTER,
        &sw.name,
        egui::FontId::proportional(11.5),
        if selected { theme::text() } else { theme::text_dim() },
    );
    if sel_t > 0.05 {
        let chk = Rect::from_center_size(Pos2::new(rect.max.x - 14.0, rect.max.y - 15.0), Vec2::splat(14.0 * sel_t));
        p.circle_filled(chk.center(), 7.0 * sel_t, theme::accent());
        rustudio_engine::ti::paint(p, chk.shrink(2.0), "check", Color32::WHITE);
    }
    resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn layout_card(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    title: &str,
    subtitle: &str,
    recommended: bool,
    mobile_wireframe: bool,
    selected: bool,
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let sel_t = ui.ctx().animate_bool_with_time(resp.id.with("sel"), selected, 0.18);
    let p = ui.painter();

    let fill = if sel_t > 0.05 {
        theme::select_bg().gamma_multiply(0.38 * sel_t)
    } else {
        theme::panel_alt()
    };
    p.rect_filled(rect, 12.0, theme::panel_alt());
    if sel_t > 0.05 {
        p.rect_filled(rect, 12.0, fill);
    }
    let border_col = if sel_t > 0.05 {
        theme::accent().gamma_multiply(0.45 + 0.55 * sel_t)
    } else if resp.hovered() {
        theme::text_dim()
    } else {
        theme::divider()
    };
    p.rect_stroke(rect, 12.0, Stroke::new(1.0 + sel_t, border_col), egui::StrokeKind::Inside);

    // Expressive layout wireframe
    let wf = Rect::from_min_max(
        rect.min + Vec2::new(10.0, 10.0),
        Pos2::new(rect.max.x - 10.0, rect.min.y + 88.0),
    );
    p.rect_filled(wf, 8.0, theme::bg());
    p.rect_stroke(wf, 8.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
    let accent = if selected { theme::accent() } else { theme::text_dim() };

    if mobile_wireframe {
        // Floating top bar pill
        let top_pill = Rect::from_center_size(
            Pos2::new(wf.center().x, wf.min.y + 11.0),
            Vec2::new(wf.width() * 0.48, 8.0),
        );
        p.rect_filled(top_pill, 4.0, theme::panel());
        // Mini 3D cube center hint
        let cube = Rect::from_center_size(wf.center() + Vec2::new(0.0, -2.0), Vec2::splat(16.0));
        p.rect_stroke(cube, 3.0, Stroke::new(1.2, accent.gamma_multiply(0.55)), egui::StrokeKind::Inside);
        // Floating bottom tool dock
        let dock = Rect::from_center_size(
            Pos2::new(wf.center().x, wf.max.y - 11.0),
            Vec2::new(wf.width() * 0.62, 10.0),
        );
        p.rect_filled(dock, 5.0, accent.gamma_multiply(0.85));
        // Left thumb joystick
        p.circle_stroke(
            Pos2::new(wf.min.x + 17.0, wf.max.y - 22.0),
            9.0,
            Stroke::new(1.3, theme::text_dim().gamma_multiply(0.75)),
        );
        p.circle_filled(Pos2::new(wf.min.x + 17.0, wf.max.y - 22.0), 3.0, accent);
    } else {
        // Classic Desktop ribbon + clearly visible left/right docked panels + viewport gizmo
        let dock_fill = theme::panel_alt();
        let line_col = theme::text_dim().gamma_multiply(0.35);
        let ribbon = Rect::from_min_max(
            wf.min + Vec2::new(1.0, 1.0),
            Pos2::new(wf.max.x - 1.0, wf.min.y + 17.0),
        );
        p.rect_filled(ribbon, CornerRadius { nw: 7, ne: 7, sw: 0, se: 0 }, accent.gamma_multiply(0.45));
        let left = Rect::from_min_max(
            Pos2::new(wf.min.x + 1.0, ribbon.max.y + 1.0),
            Pos2::new(wf.min.x + wf.width() * 0.27, wf.max.y - 1.0),
        );
        p.rect_filled(left, CornerRadius { nw: 0, ne: 0, sw: 7, se: 0 }, dock_fill);
        p.line_segment(
            [Pos2::new(left.max.x, left.min.y), Pos2::new(left.max.x, left.max.y)],
            Stroke::new(1.0, theme::divider()),
        );
        // Tiny Explorer tree skeleton lines
        for row in 0..4 {
            let y = left.min.y + 8.0 + row as f32 * 10.0;
            let indent = if row == 0 { 0.0 } else { 4.0 };
            let lw = (left.width() - 10.0 - indent).max(6.0);
            p.rect_filled(Rect::from_min_size(Pos2::new(left.min.x + 5.0 + indent, y), Vec2::new(lw, 3.0)), 1.5, line_col);
        }
        let right = Rect::from_min_max(
            Pos2::new(wf.max.x - wf.width() * 0.28, ribbon.max.y + 1.0),
            wf.max - Vec2::new(1.0, 1.0),
        );
        p.rect_filled(right, CornerRadius { nw: 0, ne: 0, sw: 0, se: 7 }, dock_fill);
        p.line_segment(
            [Pos2::new(right.min.x, right.min.y), Pos2::new(right.min.x, right.max.y)],
            Stroke::new(1.0, theme::divider()),
        );
        // Tiny Properties skeleton lines
        for row in 0..4 {
            let y = right.min.y + 8.0 + row as f32 * 10.0;
            let lw = (right.width() - 10.0).max(6.0);
            p.rect_filled(Rect::from_min_size(Pos2::new(right.min.x + 5.0, y), Vec2::new(lw, 3.0)), 1.5, line_col);
        }
        let vp_c = Pos2::new((left.max.x + right.min.x) * 0.5, (ribbon.max.y + wf.max.y) * 0.5);
        p.rect_stroke(
            Rect::from_center_size(vp_c, Vec2::splat(16.0)),
            2.5,
            Stroke::new(1.2, accent.gamma_multiply(0.65)),
            egui::StrokeKind::Inside,
        );
    }

    if recommended {
        let badge_w = 50.0;
        let badge = Rect::from_min_size(Pos2::new(wf.max.x - badge_w - 5.0, wf.min.y + 5.0), Vec2::new(badge_w, 14.0));
        p.rect_filled(badge, 4.0, theme::accent());
        p.text(badge.center(), Align2::CENTER_CENTER, "DEFAULT", egui::FontId::proportional(8.5), Color32::WHITE);
    }

    p.text(
        Pos2::new(rect.min.x + 10.0, wf.max.y + 18.0),
        Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(13.5),
        theme::text(),
    );
    p.text(
        Pos2::new(rect.min.x + 10.0, wf.max.y + 36.0),
        Align2::LEFT_CENTER,
        subtitle,
        egui::FontId::proportional(10.5),
        theme::text_dim(),
    );
    if sel_t > 0.05 {
        let chk = Rect::from_center_size(Pos2::new(rect.max.x - 16.0, wf.max.y + 18.0), Vec2::splat(15.0 * sel_t));
        p.circle_filled(chk.center(), 7.5 * sel_t, theme::accent());
        rustudio_engine::ti::paint(p, chk.shrink(2.0), "check", Color32::WHITE);
    }
    resp.clicked()
}

fn perf_pill(ui: &mut egui::Ui, w: f32, h: f32, title: &str, sub: &str, selected: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let p = ui.painter();
    let fill = if selected { theme::accent() } else { theme::panel_alt() };
    p.rect_filled(rect, 9.0, fill);
    if !selected {
        p.rect_stroke(rect, 9.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
    }
    p.text(
        Pos2::new(rect.center().x, rect.center().y - 7.0),
        Align2::CENTER_CENTER,
        title,
        egui::FontId::proportional(12.5),
        if selected { Color32::WHITE } else { theme::text() },
    );
    p.text(
        Pos2::new(rect.center().x, rect.center().y + 8.0),
        Align2::CENTER_CENTER,
        sub,
        egui::FontId::proportional(10.0),
        if selected { Color32::from_rgba_unmultiplied(255, 255, 255, 215) } else { theme::text_dim() },
    );
    resp.clicked()
}

fn toggle_row(ui: &mut egui::Ui, w: f32, title: &str, subtitle: &str, value: &mut bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 48.0), Sense::click());
    let anim_t = ui.ctx().animate_bool_with_time(resp.id.with("tog"), *value, 0.16);
    let p = ui.painter();
    p.rect_filled(rect, 10.0, theme::panel_alt());
    p.rect_stroke(rect, 10.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);

    p.text(
        Pos2::new(rect.min.x + 12.0, rect.center().y - 7.0),
        Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(12.5),
        theme::text(),
    );
    p.text(
        Pos2::new(rect.min.x + 12.0, rect.center().y + 8.0),
        Align2::LEFT_CENTER,
        subtitle,
        egui::FontId::proportional(10.5),
        theme::text_dim(),
    );

    let sw_rect = Rect::from_center_size(Pos2::new(rect.max.x - 31.0, rect.center().y), Vec2::new(40.0, 22.0));
    let a = theme::accent();
    let b = theme::divider();
    let track = Color32::from_rgb(
        (b.r() as f32 + (a.r() as f32 - b.r() as f32) * anim_t) as u8,
        (b.g() as f32 + (a.g() as f32 - b.g() as f32) * anim_t) as u8,
        (b.b() as f32 + (a.b() as f32 - b.b() as f32) * anim_t) as u8,
    );
    p.rect_filled(sw_rect, 11.0, track);
    let knob_x = sw_rect.min.x + 11.0 + (sw_rect.width() - 22.0) * anim_t;
    p.circle_filled(Pos2::new(knob_x, sw_rect.center().y), 8.5, Color32::WHITE);

    if resp.clicked() {
        *value = !*value;
        true
    } else {
        false
    }
}

#[allow(clippy::too_many_arguments)]
fn wizard_button(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    label: &str,
    leading_icon: Option<&str>,
    trailing_icon: Option<&str>,
    primary: bool,
    enabled: bool,
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let p = ui.painter();

    let (fill, stroke, fg) = if primary {
        let base = if enabled {
            theme::accent()
        } else {
            theme::accent().gamma_multiply(0.45)
        };
        let fill = if enabled && resp.is_pointer_button_down_on() {
            base.gamma_multiply(0.84)
        } else if enabled && resp.hovered() {
            base.gamma_multiply(1.08)
        } else {
            base
        };
        (fill, Stroke::NONE, Color32::WHITE)
    } else {
        let fill = if enabled && resp.is_pointer_button_down_on() {
            theme::select_bg().gamma_multiply(0.35)
        } else if enabled && resp.hovered() {
            theme::hover_bg()
        } else {
            theme::panel_alt()
        };
        (fill, Stroke::new(1.0, theme::divider()), theme::text())
    };

    p.rect_filled(rect, 11.0, fill);
    if stroke != Stroke::NONE {
        p.rect_stroke(rect, 11.0, stroke, egui::StrokeKind::Inside);
    }

    let font = egui::FontId::proportional(if primary { 14.0 } else { 13.5 });
    let galley = p.layout_no_wrap(label.to_string(), font, fg);
    let icon_sz = 15.0;
    let gap = 6.0;
    let mut total_w = galley.size().x;
    if leading_icon.is_some() {
        total_w += icon_sz + gap;
    }
    if trailing_icon.is_some() {
        total_w += icon_sz + gap;
    }
    let mut x = rect.center().x - total_w * 0.5;
    let cy = rect.center().y;

    if let Some(ic) = leading_icon {
        let ir = Rect::from_center_size(Pos2::new(x + icon_sz * 0.5, cy), Vec2::splat(icon_sz));
        rustudio_engine::ti::paint(p, ir, ic, fg);
        x += icon_sz + gap;
    }
    p.galley(Pos2::new(x, cy - galley.size().y * 0.5), galley.clone(), fg);
    x += galley.size().x;
    if let Some(ic) = trailing_icon {
        x += gap;
        let ir = Rect::from_center_size(Pos2::new(x + icon_sz * 0.5, cy), Vec2::splat(icon_sz));
        rustudio_engine::ti::paint(p, ir, ic, fg);
    }

    enabled && resp.clicked()
}
