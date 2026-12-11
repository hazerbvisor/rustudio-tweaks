//! The MCP button in the top bar (left of Collaborate) and its Studio-style
//! settings dialog (matching Experience Settings' sidebar + form + footer layout).
//!
//! - **General**: master pill toggle, transport / Web session URL, Bearer token
//!   controls, and paired OAuth 2.1 clients with per-client revocation.
//! - **Permissions**: allowed tool-group pill toggles (live Team Create writes
//!   off by default) and confirmation policy.
//! - **Connect**: copyable Streamable HTTP JSON, endpoint URL,
//!   Authorization header, and (on desktop) stdio / CLI configs.
//! - **Activity**: live call log with status pills, expandable arguments &
//!   results, and inline Allow / Deny actions.

use egui::{Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rustudio_engine::theme;

use super::clip_text;
#[cfg(not(target_arch = "wasm32"))]
use super::settings::DEFAULT_PORT;
use super::settings::{Confirm, Group};
use crate::app::Editor;

const SIDEBAR_WIDTH: f32 = 192.0;
const ENTRY_HEIGHT: f32 = 38.0;
const FOOTER_HEIGHT: f32 = 52.0;
const LABEL_COL_WIDTH: f32 = 166.0;
const STUDIO_BLUE: Color32 = Color32::from_rgb(0, 162, 255);
const STUDIO_BLUE_HOVER: Color32 = Color32::from_rgb(38, 178, 255);
const STUDIO_GREEN: Color32 = Color32::from_rgb(52, 199, 89);

/// Temp-data key (`Vec<egui::Rect>`) storing non-scrollable MCP dialog chrome
/// rects (top tab bar / sidebar + bottom footer containing `Copy URL` / `Done`)
/// so mobile `TouchScroll` passes taps directly to buttons without buffering.
pub const MCP_NO_SCROLL_RECTS_KEY: &str = "mcp_no_scroll_rects";

#[inline]
fn mcp_touch_sized(narrow: bool) -> bool {
    narrow
        || rustudio_core::rustudio_settings::touch_device()
        || rustudio_core::rustudio_settings::mobile_ui()
}

/// Sidebar pages matching Experience Settings' category list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Hash)]
pub enum Tab {
    #[default]
    Settings,
    Permissions,
    Connect,
    Activity,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Settings, Tab::Permissions, Tab::Connect, Tab::Activity];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Settings => "General",
            Tab::Permissions => "Permissions",
            Tab::Connect => "Connect",
            Tab::Activity => "Activity",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Tab::Settings => "settings",
            Tab::Permissions => "shield",
            Tab::Connect => "plug",
            Tab::Activity => "terminal",
        }
    }
}

fn copy_text(ctx: &egui::Context, text: String) {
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

fn mark_copied(ctx: &egui::Context, key: &str) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(("mcp_copied_at", key)), now));
    ctx.request_repaint_after(std::time::Duration::from_millis(1600));
}

fn is_recently_copied(ctx: &egui::Context, key: &str) -> bool {
    let now = ctx.input(|i| i.time);
    ctx.data(|d| d.get_temp::<f64>(egui::Id::new(("mcp_copied_at", key))))
        .is_some_and(|t| now >= t && (now - t) < 1.5)
}

/// Where this rustudio binary is (for the desktop stdio command).
fn exe() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "rustudio".into())
    }
    #[cfg(target_arch = "wasm32")]
    {
        "rustudio".into()
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub struct Snippets {
    pub claude_http: String,
    pub claude_stdio: String,
    pub json_http: String,
    pub json_stdio: String,
}

/// The connect commands / configs for a URL and token.
pub fn snippets(url: &str, token: Option<&str>) -> Snippets {
    let exe = exe();
    let header = token.map(|t| format!(" --header \"Authorization: Bearer {t}\"")).unwrap_or_default();
    let headers = token.map(|t| serde_json::json!({ "Authorization": format!("Bearer {t}") }));
    let mut http = serde_json::json!({ "type": "http", "url": url });
    if let Some(h) = headers {
        http["headers"] = h;
    }
    Snippets {
        claude_http: format!("claude mcp add --scope user --transport http rustudio {url}{header}"),
        claude_stdio: format!("claude mcp add --scope user rustudio -- {} mcp", shell_quote(&exe)),
        json_http: serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": { "rustudio": http } })).unwrap_or_default(),
        json_stdio: serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": { "rustudio": { "command": exe, "args": ["mcp"] } } })).unwrap_or_default(),
    }
}

impl Editor {
    /// Short badge label + color for the sidebar pill, plus one-line status for tooltip/footer.
    fn mcp_status_badge(&self) -> (Color32, &'static str, String) {
        if let Some(e) = &self.mcp.error {
            return (theme::error(), "Error", format!("Couldn't start: {e}"));
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if !self.mcp.auth_requests.is_empty() {
                let n = self.mcp.auth_requests.len();
                return (theme::warn(), "Approval Needed", format!("{n} OAuth client(s) waiting for approval"));
            }
            if !self.mcp.confirm.is_empty() {
                let n = self.mcp.confirm.len();
                return (theme::warn(), "Waiting for OK", format!("{n} call(s) waiting for your OK"));
            }
            let local_port = self.mcp.port();
            let Some(web) = &self.mcp.web else {
                if let Some(p) = local_port {
                    return (STUDIO_GREEN, "Listening", format!("Listening on 127.0.0.1:{p}"));
                }
                return (theme::text_dim(), "Off", "Server is turned off".into());
            };
            let local_suffix = local_port.map(|p| format!(" · 127.0.0.1:{p}")).unwrap_or_default();
            match web.state() {
                super::web_transport::WebState::Connecting => {
                    if let Some(p) = local_port {
                        (STUDIO_GREEN, "Listening", format!("127.0.0.1:{p} · connecting to relay…"))
                    } else {
                        (theme::warn(), "Connecting", "Connecting to MCP relay…".into())
                    }
                }
                super::web_transport::WebState::Reconnecting { attempt, reason } => {
                    if let Some(p) = local_port {
                        (STUDIO_GREEN, "Listening", format!("127.0.0.1:{p} · relay reconnecting (#{attempt})"))
                    } else {
                        (theme::warn(), "Reconnecting", format!("Reconnecting (#{attempt}): {reason}"))
                    }
                }
                super::web_transport::WebState::Error(e) => (theme::error(), "Relay Error", format!("Relay error: {e}")),
                super::web_transport::WebState::Connected => {
                    let clients = self.mcp.clients();
                    if clients.is_empty() {
                        (STUDIO_GREEN, "Connected", format!("Connected to relay{local_suffix} · no clients yet"))
                    } else {
                        let names: Vec<String> = clients.iter().map(|c| c.name.clone()).collect();
                        (STUDIO_BLUE, "Active", format!("{} client(s): {}", clients.len(), names.join(", ")))
                    }
                }
            }
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let Some(port) = self.mcp.port() else {
                return (theme::text_dim(), "Off", "Server is turned off".into());
            };
            if !self.mcp.confirm.is_empty() {
                let n = self.mcp.confirm.len();
                return (theme::warn(), "Waiting for OK", format!("{n} call(s) waiting for your OK"));
            }
            let clients = self.mcp.clients();
            if clients.is_empty() {
                (STUDIO_GREEN, "Listening", format!("Listening on 127.0.0.1:{port} · no clients yet"))
            } else {
                let names: Vec<String> = clients.iter().map(|c| c.name.clone()).collect();
                (STUDIO_BLUE, "Active", format!("127.0.0.1:{port} · {} client(s): {}", clients.len(), names.join(", ")))
            }
        }
    }

    /// One line of state for the button's tooltip and external callers.
    pub fn mcp_status_text(&self) -> (Color32, String) {
        let (col, _, text) = self.mcp_status_badge();
        (col, text)
    }

    fn mcp_current_url(&self) -> String {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            let port = self.mcp.port().unwrap_or(self.mcp.settings.port);
            format!("http://127.0.0.1:{port}/mcp")
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.mcp
                .url()
                .unwrap_or_else(|| super::web_transport::fallback_mcp_url(&self.mcp.settings.session_id))
        }
    }

    /// Measured width of [`Self::mcp_top_button`].
    pub fn mcp_top_button_width(&self, ui: &egui::Ui, compact: bool) -> f32 {
        let clients = self.mcp.clients().len();
        if compact {
            if clients > 0 {
                let g = ui.painter().layout_no_wrap(
                    clients.to_string(),
                    egui::FontId::proportional(11.0),
                    theme::text(),
                );
                return 26.0 + g.size().x + 4.0;
            }
            return 24.0;
        }
        let label = if clients > 0 { format!("MCP {clients}") } else { "MCP".into() };
        let galley = ui
            .painter()
            .layout_no_wrap(label, egui::FontId::proportional(13.0), theme::text());
        galley.size().x + 26.0
    }

    /// The top bar's MCP button (drawn right to left, so it lands left of Collaborate).
    pub fn mcp_top_button(&mut self, ui: &mut egui::Ui, compact: bool) {
        let (col, text) = self.mcp_status_text();
        let clients = self.mcp.clients().len();
        if compact {
            let count_galley = (clients > 0).then(|| {
                ui.painter().layout_no_wrap(
                    clients.to_string(),
                    egui::FontId::proportional(11.0),
                    theme::text(),
                )
            });
            let w = count_galley.as_ref().map_or(24.0, |g| 26.0 + g.size().x + 4.0);
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
            let bg = if self.mcp.panel_open {
                theme::active_tab()
            } else if resp.hovered() {
                theme::hover_bg()
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(r, 4.0, bg);
            ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
            let icon_cx = if count_galley.is_some() { r.min.x + 12.0 } else { r.center().x };
            let icon_r = egui::Rect::from_center_size(Pos2::new(icon_cx, r.center().y), Vec2::splat(14.0));
            rustudio_engine::ti::paint(ui.painter(), icon_r, "plug-connected", theme::text());
            ui.painter().circle_filled(Pos2::new(icon_r.max.x + 1.0, r.min.y + 5.0), 3.0, col);
            if let Some(g) = count_galley {
                ui.painter().galley(
                    Pos2::new(r.min.x + 23.0, r.center().y - g.size().y / 2.0),
                    g,
                    theme::text(),
                );
            }
            self.ui_rects.insert("mcp.button", r);
            if resp.on_hover_text(format!("MCP Server: {text}")).clicked() {
                self.mcp.panel_open = !self.mcp.panel_open;
            }
            return;
        }
        let label = if clients > 0 { format!("MCP {clients}") } else { "MCP".into() };
        let font = egui::FontId::proportional(13.0);
        let galley = ui.painter().layout_no_wrap(label, font, theme::text());
        let size = Vec2::new(galley.size().x + 26.0, 24.0);
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let bg = if self.mcp.panel_open {
            theme::active_tab()
        } else if resp.hovered() {
            theme::hover_bg()
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(r, 4.0, bg);
        ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, theme::divider()), egui::StrokeKind::Inside);
        let dot = Pos2::new(r.min.x + 10.0, r.center().y);
        ui.painter().circle_filled(dot, 4.0, col);
        ui.painter().galley(Pos2::new(r.min.x + 18.0, r.center().y - galley.size().y / 2.0), galley, theme::text());
        self.ui_rects.insert("mcp.button", r);
        if resp.on_hover_text(format!("MCP Server: {text}")).clicked() {
            self.mcp.panel_open = !self.mcp.panel_open;
        }
    }

    /// Ensures the MCP server/session settings are initialized before UI reads
    /// `session_id`, URL, or status (avoids an empty session URL on frame 1).
    pub fn mcp_ensure_init(&mut self) {
        self.mcp.init(crate::layout_store::enabled(&self.harness));
    }

    /// The Experience-Settings-style MCP dialog plus confirmation modals.
    pub fn mcp_windows(&mut self, ctx: &egui::Context) {
        self.mcp_ensure_init();
        if self.mcp.panel_open {
            let screen = ctx.content_rect();
            let [ins_l, ins_t, ins_r, ins_b] = crate::android_bridge::safe_insets_for(ctx);
            let safe = Rect::from_min_max(
                Pos2::new(screen.min.x + ins_l, screen.min.y + ins_t),
                Pos2::new(
                    (screen.max.x - ins_r).max(screen.min.x + ins_l + 260.0),
                    (screen.max.y - ins_b).max(screen.min.y + ins_t + 240.0),
                ),
            );
            let narrow = safe.width() < 640.0 || safe.height() < 500.0 || rustudio_core::rustudio_settings::mobile_ui();
            let pad = if narrow { Vec2::new(12.0, 12.0) } else { Vec2::splat(40.0) };
            let max_size = (safe.size() - pad).max(Vec2::new(260.0, 220.0));
            let def_size = if narrow {
                max_size
            } else {
                Vec2::new(820.0, 580.0).min(max_size)
            };
            let def_pos = safe.center() - def_size * 0.5;

            let mut open = true;
            let mut want_close = false;
            let mut no_scroll_rects: Vec<Rect> = Vec::new();
            let mut body_top_y: Option<f32> = None;
            let mut win = egui::Window::new("MCP Server")
                .id(egui::Id::new("mcp_panel"))
                .order(egui::Order::Foreground)
                .open(&mut open)
                .constrain_to(safe)
                .max_size(max_size)
                .resizable(!narrow)
                .movable(!narrow)
                .collapsible(false)
                .frame(
                    egui::Frame::window(&ctx.global_style())
                        .fill(theme::panel())
                        .inner_margin(egui::Margin::ZERO)
                        .stroke(Stroke::new(1.0, theme::divider())),
                );
            win = if narrow {
                win.fixed_pos(def_pos).fixed_size(def_size)
            } else {
                win.default_pos(def_pos)
                    .default_size(def_size)
                    .min_size(Vec2::new(640.0, 420.0).min(max_size))
            };

            win.show(ctx, |ui| {
                let full = ui.available_rect_before_wrap();
                let min_w = if narrow { full.width().max(240.0) } else { full.width().max(640.0) };
                let min_h = if narrow { full.height().max(180.0) } else { full.height().max(390.0) };
                let full = Rect::from_min_size(full.min, Vec2::new(min_w, min_h));
                body_top_y = Some(full.min.y);
                ui.allocate_rect(full, Sense::hover());

                let touch_sized = mcp_touch_sized(narrow);
                let footer_h = if touch_sized { FOOTER_HEIGHT } else { FOOTER_HEIGHT };
                let body_h = (full.height() - footer_h - 1.0).max(120.0);
                let hsep_rect = Rect::from_min_size(Pos2::new(full.min.x, full.min.y + body_h), Vec2::new(full.width(), 1.0));
                let footer_rect = Rect::from_min_max(Pos2::new(full.min.x, hsep_rect.max.y), full.max);
                no_scroll_rects.push(footer_rect);

                let p = ui.painter();
                p.rect_filled(footer_rect, 0.0, theme::panel_dark());
                p.rect_filled(hsep_rect, 0.0, theme::divider());

                if narrow {
                    // Compact top tab strip for narrow / mobile screens (portrait & landscape)
                    let tab_bar_h = 42.0;
                    let tab_rect = Rect::from_min_size(full.min, Vec2::new(full.width(), tab_bar_h));
                    no_scroll_rects.push(tab_rect);
                    let tab_sep = Rect::from_min_size(Pos2::new(full.min.x, tab_rect.max.y), Vec2::new(full.width(), 1.0));
                    let content_outer = Rect::from_min_max(Pos2::new(full.min.x, tab_sep.max.y), Pos2::new(full.max.x, hsep_rect.min.y));

                    let p = ui.painter();
                    p.rect_filled(tab_rect, 0.0, theme::panel_dark());
                    p.rect_filled(tab_sep, 0.0, theme::divider());
                    p.rect_filled(content_outer, 0.0, theme::panel());

                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(tab_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| {
                            ui.set_clip_rect(tab_rect);
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            self.mcp_draw_top_tabs(ui, tab_rect.width());
                        },
                    );

                    let content_inner = Rect::from_min_max(
                        Pos2::new(content_outer.min.x + 14.0, content_outer.min.y + 10.0),
                        Pos2::new(content_outer.max.x - 10.0, content_outer.max.y - 8.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(content_inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        |ui| {
                            ui.set_clip_rect(content_outer);
                            egui::ScrollArea::vertical()
                                .id_salt(("mcp_scroll", self.mcp.tab))
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width((content_inner.width() - 10.0).max(200.0));
                                    self.mcp_draw_page(ui, true);
                                });
                        },
                    );
                } else {
                    // Full Experience Settings split: left sidebar + right scrollable content
                    let sidebar_rect = Rect::from_min_size(full.min, Vec2::new(SIDEBAR_WIDTH, body_h));
                    no_scroll_rects.push(sidebar_rect);
                    let vsep_rect = Rect::from_min_size(Pos2::new(sidebar_rect.max.x, full.min.y), Vec2::new(1.0, body_h));
                    let content_outer = Rect::from_min_max(Pos2::new(vsep_rect.max.x, full.min.y), Pos2::new(full.max.x, full.min.y + body_h));

                    let p = ui.painter();
                    p.rect_filled(sidebar_rect, 0.0, theme::panel_dark());
                    p.rect_filled(content_outer, 0.0, theme::panel());
                    p.rect_filled(vsep_rect, 0.0, theme::divider());

                    let sidebar_inner = Rect::from_min_max(
                        Pos2::new(sidebar_rect.min.x, sidebar_rect.min.y + 8.0),
                        Pos2::new(sidebar_rect.max.x, sidebar_rect.max.y - 8.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(sidebar_inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        |ui| {
                            ui.set_clip_rect(sidebar_rect);
                            ui.spacing_mut().item_spacing = Vec2::ZERO;
                            self.mcp_draw_sidebar(ui);
                        },
                    );

                    let content_inner = Rect::from_min_max(
                        Pos2::new(content_outer.min.x + 26.0, content_outer.min.y + 18.0),
                        Pos2::new(content_outer.max.x - 18.0, content_outer.max.y - 14.0),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(content_inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        |ui| {
                            ui.set_clip_rect(content_outer);
                            egui::ScrollArea::vertical()
                                .id_salt(("mcp_scroll", self.mcp.tab))
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width((content_inner.width() - 16.0).max(240.0));
                                    self.mcp_draw_page(ui, false);
                                });
                        },
                    );
                }

                // Sticky footer
                let footer_inner = footer_rect.shrink2(Vec2::new(if narrow { 10.0 } else { 18.0 }, 6.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(footer_inner)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    |ui| {
                        ui.set_clip_rect(footer_rect);
                        self.mcp_draw_footer(ui, narrow, &mut want_close);
                    },
                );
            });

            self.mcp.panel_open = open && !want_close;
            if let Some(r) = ctx.memory(|m| m.area_rect(egui::Id::new("mcp_panel"))) {
                self.ui_rects.insert("mcp.panel", r);
                if let Some(top_y) = body_top_y {
                    if top_y > r.min.y {
                        no_scroll_rects.push(Rect::from_min_max(r.min, Pos2::new(r.max.x, top_y)));
                    }
                }
            }
            if self.mcp.panel_open {
                ctx.data_mut(|d| {
                    d.insert_temp(egui::Id::new(MCP_NO_SCROLL_RECTS_KEY), no_scroll_rects);
                });
            } else {
                ctx.data_mut(|d| {
                    d.remove::<Vec<Rect>>(egui::Id::new(MCP_NO_SCROLL_RECTS_KEY));
                });
            }
        } else {
            ctx.data_mut(|d| {
                d.remove::<Vec<Rect>>(egui::Id::new(MCP_NO_SCROLL_RECTS_KEY));
            });
        }

        // Draw approval modals after mcp_panel so they always sit on top of it
        // and above mobile chrome.
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        self.mcp_auth_ui(ctx);
        self.mcp_confirm_ui(ctx);
    }

    fn mcp_draw_sidebar(&mut self, ui: &mut egui::Ui) {
        let (col, badge, _) = self.mcp_status_badge();
        ui.add_space(4.0);
        egui::Frame::NONE
            .inner_margin(egui::Margin { left: 14, right: 12, top: 4, bottom: 10 })
            .show(ui, |ui| {
                #[cfg(target_arch = "wasm32")]
                let title = "Rustudio Web";
                #[cfg(not(target_arch = "wasm32"))]
                let title = "Rustudio MCP";
                ui.add(egui::Label::new(RichText::new(title).strong().size(13.0).color(theme::text())).truncate());
                ui.add_space(4.0);
                let pill_bg = Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 32);
                egui::Frame::NONE
                    .fill(pill_bg)
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(egui::Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            let (dr, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                            ui.painter().circle_filled(dr.center(), 3.2, col);
                            ui.label(RichText::new(badge).size(10.5).color(col));
                        });
                    });
            });

        let (div_r, _) = ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, 1.0), Sense::hover());
        ui.painter().rect_filled(div_r, 0.0, theme::divider());
        ui.add_space(6.0);

        for tab in Tab::ALL {
            let selected = self.mcp.tab == tab;
            let (r, resp) = ui.allocate_exact_size(Vec2::new(SIDEBAR_WIDTH, ENTRY_HEIGHT), Sense::click());
            let p = ui.painter();

            if selected {
                p.rect_filled(r, 0.0, theme::active_tab());
                let bar = Rect::from_min_size(r.min, Vec2::new(3.0, r.height()));
                p.rect_filled(bar, 0.0, STUDIO_BLUE);
            } else if resp.hovered() {
                p.rect_filled(r, 0.0, theme::hover_bg());
            }

            let icon_col = if selected {
                STUDIO_BLUE
            } else if resp.hovered() {
                theme::text()
            } else {
                theme::text_dim()
            };
            let icon_r = Rect::from_center_size(Pos2::new(r.min.x + 22.0, r.center().y), Vec2::splat(16.0));
            rustudio_engine::ti::paint(p, icon_r, tab.icon(), icon_col);

            let text_col = if selected { Color32::WHITE } else { theme::text() };
            p.text(
                Pos2::new(r.min.x + 38.0, r.center().y),
                egui::Align2::LEFT_CENTER,
                tab.label(),
                FontId::proportional(13.0),
                text_col,
            );

            if tab == Tab::Activity && !self.mcp.activity.is_empty() {
                let count = self.mcp.activity.len().to_string();
                let badge_col = if !self.mcp.confirm.is_empty() { theme::warn() } else { theme::text_dim() };
                p.text(
                    Pos2::new(r.max.x - 14.0, r.center().y),
                    egui::Align2::RIGHT_CENTER,
                    count,
                    FontId::proportional(11.0),
                    badge_col,
                );
            } else if tab == Tab::Settings && self.mcp.error.is_some() {
                p.circle_filled(Pos2::new(r.max.x - 14.0, r.center().y), 4.0, theme::error());
            }

            if resp.clicked() {
                self.mcp.tab = tab;
            }
        }
    }

    fn mcp_draw_top_tabs(&mut self, ui: &mut egui::Ui, total_w: f32) {
        let tab_w = (total_w / Tab::ALL.len() as f32).max(60.0);
        for tab in Tab::ALL {
            let selected = self.mcp.tab == tab;
            let (r, resp) = ui.allocate_exact_size(Vec2::new(tab_w, 42.0), Sense::click());
            let p = ui.painter();
            if selected {
                p.rect_filled(r, 0.0, theme::active_tab());
                let bar = Rect::from_min_size(Pos2::new(r.min.x, r.max.y - 3.0), Vec2::new(r.width(), 3.0));
                p.rect_filled(bar, 0.0, STUDIO_BLUE);
            } else if resp.hovered() {
                p.rect_filled(r, 0.0, theme::hover_bg());
            }
            let col = if selected { Color32::WHITE } else { theme::text_dim() };
            let label = if tab == Tab::Activity && !self.mcp.activity.is_empty() {
                format!("{} ({})", tab.label(), self.mcp.activity.len())
            } else {
                tab.label().to_string()
            };
            p.text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(12.0), col);
            if resp.clicked() {
                self.mcp.tab = tab;
            }
        }
    }

    fn mcp_draw_footer(&mut self, ui: &mut egui::Ui, narrow: bool, want_close: &mut bool) {
        let (col, _, text) = self.mcp_status_badge();
        let touch_sized = mcp_touch_sized(narrow);
        // Lay out action buttons right-to-left first so long status text on
        // narrow mobile screens never pushes Copy URL / Done off-screen.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if primary_btn(ui, "Done", if narrow { 64.0 } else { 84.0 }, touch_sized).clicked() {
                *want_close = true;
            }
            ui.add_space(6.0);
            let copy_key = if self.mcp.tab == Tab::Connect { "footer_json" } else { "footer_url" };
            let copy_label = if is_recently_copied(ui.ctx(), copy_key) {
                "Copied!"
            } else if self.mcp.tab == Tab::Connect {
                "Copy JSON"
            } else {
                "Copy URL"
            };
            if secondary_btn(ui, copy_label, if narrow { 82.0 } else { 94.0 }, touch_sized).clicked() {
                let url = self.mcp_current_url();
                if self.mcp.tab == Tab::Connect {
                    let token = self.mcp.settings.require_token.then_some(self.mcp.settings.token.as_str());
                    copy_text(ui.ctx(), snippets(&url, token).json_http);
                } else {
                    copy_text(ui.ctx(), url);
                }
                mark_copied(ui.ctx(), copy_key);
            }
            if self.mcp.error.is_some() {
                ui.add_space(6.0);
                if secondary_btn(ui, "Retry", 58.0, touch_sized).clicked() {
                    self.mcp.retry();
                }
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (dr, _) = ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                ui.painter().circle_filled(dr.center(), 4.0, col);
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(theme::text_dim())).truncate());
            });
        });
    }

    fn mcp_draw_page(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let touch_sized = mcp_touch_sized(narrow);
        if touch_sized {
            ui.spacing_mut().interact_size.y = ui.spacing().interact_size.y.max(36.0);
        }
        // Page title header (matching Experience Settings)
        ui.label(RichText::new(self.mcp.tab.label()).size(20.0).strong().color(Color32::WHITE));
        ui.add_space(10.0);
        section_divider(ui);
        ui.add_space(12.0);

        match self.mcp.tab {
            Tab::Settings => self.mcp_settings_ui(ui, narrow),
            Tab::Permissions => self.mcp_permissions_ui(ui, narrow),
            Tab::Connect => self.mcp_connect_ui(ui, touch_sized),
            Tab::Activity => self.mcp_activity_ui(ui, touch_sized),
        }
    }

    fn mcp_settings_ui(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let mut changed = false;
        let touch_sized = mcp_touch_sized(narrow);

        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let forced = std::env::var_os("RUSTUDIO_MCP").is_some_and(|v| !v.is_empty() && v != "0");
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let forced = false;

        section_heading(ui, "Server");
        ui.add_space(8.0);
        setting_row(ui, narrow, "MCP Server", |ui| {
            changed |= toggle_row(ui, &mut self.mcp.settings.enabled, None, touch_sized);
            if forced {
                ui.add_space(3.0);
                ui.label(RichText::new("Forced on via RUSTUDIO_MCP").size(11.5).color(theme::text_dim()));
            }
        });

        ui.add_space(12.0);
        section_divider(ui);
        ui.add_space(12.0);

        section_heading(ui, "Transport");
        ui.add_space(8.0);
        setting_row(ui, narrow, "Protocol", |ui| {
            #[cfg(target_arch = "wasm32")]
            ui.label(RichText::new("Streamable HTTP (WebSocket relay + OAuth 2.1)").size(12.5).color(theme::text()));
            #[cfg(any(target_os = "ios", target_os = "android"))]
            ui.label(RichText::new("Streamable HTTP (Local 127.0.0.1 + Cloud Relay)").size(12.5).color(theme::text()));
            #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
            ui.label(RichText::new("Streamable HTTP (127.0.0.1)").size(12.5).color(theme::text()));
        });
        ui.add_space(8.0);

        #[cfg(not(target_arch = "wasm32"))]
        {
            let port_label = if cfg!(any(target_os = "ios", target_os = "android")) { "Local Port" } else { "Port" };
            setting_row(ui, narrow, port_label, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let mut port = self.mcp.settings.port;
                    if ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed() {
                        self.mcp.settings.port = port;
                        changed = true;
                        self.mcp.retry();
                    }
                    if port != DEFAULT_PORT && secondary_small_btn(ui, "Default", touch_sized).clicked() {
                        self.mcp.settings.port = DEFAULT_PORT;
                        changed = true;
                        self.mcp.retry();
                    }
                    if let Some(p) = self.mcp.port() {
                        if self.mcp.env_port.is_some() {
                            ui.label(RichText::new(format!("using {p} (RUSTUDIO_MCP)")).size(11.5).color(theme::text_dim()));
                        } else if p != self.mcp.settings.port {
                            ui.label(RichText::new(format!("using {p} (port taken)")).size(11.5).color(theme::text_dim()));
                        }
                    }
                });
            });
            #[cfg(any(target_os = "ios", target_os = "android"))]
            ui.add_space(8.0);
        }

        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            let url = self.mcp_current_url();
            setting_row(ui, narrow, "Endpoint URL", |ui| {
                mono_pill_box(ui, &url);
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    let url_copy_lbl = if is_recently_copied(ui.ctx(), "settings_url") { "Copied!" } else { "Copy URL" };
                    if secondary_small_btn(ui, url_copy_lbl, touch_sized).clicked() {
                        copy_text(ui.ctx(), url.clone());
                        mark_copied(ui.ctx(), "settings_url");
                    }
                    if secondary_small_btn(ui, "New URL", touch_sized)
                        .on_hover_text("Rotates your session URL; existing clients will need the new URL")
                        .clicked()
                    {
                        self.mcp.settings.session_id = super::settings::new_session_id();
                        changed = true;
                        self.mcp.retry();
                    }
                });
            });
        }

        ui.add_space(12.0);
        section_divider(ui);
        ui.add_space(12.0);

        section_heading(ui, "Authentication");
        ui.add_space(8.0);
        setting_row(ui, narrow, "Require Token", |ui| {
            changed |= toggle_row(ui, &mut self.mcp.settings.require_token, None, touch_sized);
        });
        ui.add_space(8.0);
        setting_row(ui, narrow, "Bearer Token", |ui| {
            let shown = ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::new("mcp_show_token"))).unwrap_or(false);
            let t = self.mcp.settings.token.clone();
            let display = if shown {
                t.clone()
            } else {
                format!("{}••••••••••••", &t[..t.len().min(6)])
            };
            mono_pill_box(ui, &display);
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if secondary_small_btn(ui, if shown { "Hide" } else { "Show" }, touch_sized).clicked() {
                    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("mcp_show_token"), !shown));
                }
                let tok_copy_lbl = if is_recently_copied(ui.ctx(), "settings_token") { "Copied!" } else { "Copy Token" };
                if secondary_small_btn(ui, tok_copy_lbl, touch_sized).clicked() {
                    copy_text(ui.ctx(), t);
                    mark_copied(ui.ctx(), "settings_token");
                }
                if secondary_small_btn(ui, "Rotate Token", touch_sized)
                    .on_hover_text("Generates a new secret token")
                    .clicked()
                {
                    self.mcp.settings.token = super::settings::new_token();
                    changed = true;
                }
            });
        });

        if !self.mcp.settings.require_token {
            ui.add_space(8.0);
            let msg = if cfg!(target_arch = "wasm32") {
                "Token auth is off — anyone with the URL can control this tab."
            } else if cfg!(any(target_os = "ios", target_os = "android")) {
                "Token auth is off — anyone with the URL can control this session."
            } else {
                "Token auth is off — any local app can control Rustudio."
            };
            warning_banner(ui, msg);
        }

        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            if let Some(w) = &self.mcp.web {
                let oauth = w.oauth_clients();
                if !oauth.is_empty() {
                    ui.add_space(12.0);
                    section_divider(ui);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Paired OAuth Clients").size(14.5).strong().color(Color32::WHITE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if secondary_small_btn(ui, "Revoke All", touch_sized).clicked() {
                                w.revoke_all_oauth();
                            }
                        });
                    });
                    ui.add_space(6.0);
                    for c in oauth {
                        card_frame(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&c.name).size(12.5).color(theme::text()));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if secondary_small_btn(ui, "Revoke", touch_sized).clicked() {
                                        w.revoke_client(&c.client_id);
                                    }
                                });
                            });
                        });
                        ui.add_space(4.0);
                    }
                }
            }
            if cfg!(any(target_os = "ios", target_os = "android")) || rustudio_core::rustudio_settings::mobile_ui() {
                ui.add_space(10.0);
                let hint = if cfg!(target_arch = "wasm32") {
                    "Keep Rustudio Web in the foreground while an agent calls tools (iOS pauses background tabs)."
                } else {
                    "Keep Rustudio in the foreground while an agent calls tools (mobile OSes pause background apps)."
                };
                info_banner(ui, hint);
            }
        }

        if changed {
            self.mcp.save_settings();
        }
    }

    fn mcp_permissions_ui(&mut self, ui: &mut egui::Ui, narrow: bool) {
        let mut changed = false;
        let touch_sized = mcp_touch_sized(narrow);

        section_heading(ui, "Allowed Tool Groups");
        ui.add_space(10.0);
        for (i, g) in Group::ALL.iter().copied().enumerate() {
            if i > 0 {
                ui.add_space(8.0);
            }
            let on = self.mcp.settings.groups.get_mut(g);
            let label = g.label();
            let hint = g.hint();
            setting_row(ui, narrow, label, |ui| {
                changed |= toggle_row(ui, on, Some(hint), touch_sized);
                if g == Group::Live && *on {
                    ui.add_space(4.0);
                    warning_banner(ui, "Edits replicate to all Team Create collaborators.");
                }
            });
        }

        ui.add_space(14.0);
        section_divider(ui);
        ui.add_space(12.0);

        section_heading(ui, "Confirmation Prompt");
        ui.add_space(8.0);
        setting_row(ui, narrow, "Ask Before", |ui| {
            for c in [Confirm::Never, Confirm::Live, Confirm::Writes] {
                let selected = self.mcp.settings.confirm == c;
                changed |= ui
                    .radio_value(
                        &mut self.mcp.settings.confirm,
                        c,
                        RichText::new(c.label()).size(13.0).color(if selected { Color32::WHITE } else { theme::text() }),
                    )
                    .changed();
                ui.add_space(2.0);
            }
        });

        if self.mcp.allow_all {
            ui.add_space(8.0);
            card_frame(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("All calls allowed for this session.").size(12.0).color(theme::warn()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if secondary_small_btn(ui, "Ask Again", touch_sized).clicked() {
                            self.mcp.allow_all = false;
                        }
                    });
                });
            });
        }

        if changed {
            self.mcp.save_settings();
        }
    }

    fn mcp_connect_ui(&mut self, ui: &mut egui::Ui, touch_sized: bool) {
        let url = self.mcp_current_url();
        let token = self.mcp.settings.require_token.then_some(self.mcp.settings.token.as_str());
        let sn = snippets(&url, token);

        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            let local_url = self.mcp.local_url();
            let local_sn = snippets(&local_url, token);
            snippet_card(ui, "Local Streamable HTTP Endpoint (Termux / On-Device / adb forward)", &local_url, 1, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "Local Streamable HTTP JSON", &local_sn.json_http, 7, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "Remote Relay Endpoint URL", &url, 1, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "Remote Streamable HTTP JSON", &sn.json_http, 7, touch_sized);
            if let Some(t) = token {
                ui.add_space(10.0);
                let hdr = format!("Authorization: Bearer {t}");
                snippet_card(ui, "Authorization Header", &hdr, 1, touch_sized);
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            snippet_card(ui, "MCP Endpoint URL", &url, 1, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "Streamable HTTP JSON", &sn.json_http, 7, touch_sized);
            if let Some(t) = token {
                ui.add_space(10.0);
                let hdr = format!("Authorization: Bearer {t}");
                snippet_card(ui, "Authorization Header", &hdr, 1, touch_sized);
            }
        }

        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            snippet_card(ui, "Streamable HTTP JSON", &sn.json_http, 7, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "Stdio Bridge JSON (any window)", &sn.json_stdio, 6, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "CLI (stdio bridge)", &sn.claude_stdio, 1, touch_sized);
            ui.add_space(10.0);
            snippet_card(ui, "CLI (direct HTTP)", &sn.claude_http, 1, touch_sized);
        }
    }

    fn mcp_activity_ui(&mut self, ui: &mut egui::Ui, touch_sized: bool) {
        if self.mcp.activity.is_empty() {
            card_frame(ui, |ui| {
                ui.add_space(12.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No MCP calls yet").size(13.0).color(theme::text_dim()));
                });
                ui.add_space(12.0);
            });
            return;
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{} recent call(s)", self.mcp.activity.len())).size(12.0).color(theme::text_dim()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if secondary_small_btn(ui, "Clear History", touch_sized).clicked() {
                    self.mcp.activity.retain(|a| a.ok.is_none());
                }
            });
        });
        ui.add_space(8.0);

        let mut answer = None;
        for a in self.mcp.activity.iter() {
            let waiting = self.mcp.confirm.iter().any(|(_, id, _)| *id == a.id);
            let (badge, col) = match a.ok {
                Some(true) => ("OK", STUDIO_GREEN),
                Some(false) => ("ERR", theme::error()),
                None if waiting => ("ASK", theme::warn()),
                None => ("RUN", STUDIO_BLUE),
            };
            let ms = a
                .ms
                .map(|m| format!("{m} ms"))
                .unwrap_or_else(|| format!("{:.0} s", a.started.elapsed().as_secs_f32()));

            card_frame(ui, |ui| {
                let head = format!("{}  [{}]  {}  ·  {}  ·  {ms}", a.at, badge, a.tool, a.client);
                let row_col = if a.ok == Some(false) { theme::error() } else { col };
                egui::CollapsingHeader::new(RichText::new(head).color(row_col).monospace().size(12.0))
                    .id_salt(("mcp_act", a.id))
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        ui.label(RichText::new("Arguments").size(11.0).color(theme::text_dim()));
                        ui.label(RichText::new(&a.args).monospace().size(11.5).color(theme::text()));
                        if a.ok.is_some() {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Result").size(11.0).color(theme::text_dim()));
                            let mut r = a.result.clone();
                            clip_text(&mut r, 1500);
                            ui.label(RichText::new(r).monospace().size(11.5).color(theme::text()));
                        } else if waiting {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if primary_btn(ui, "Allow", 72.0, touch_sized).clicked() {
                                    answer = Some((a.id, true));
                                }
                                if secondary_btn(ui, "Deny", 72.0, touch_sized).clicked() {
                                    answer = Some((a.id, false));
                                }
                            });
                        }
                    });
            });
            ui.add_space(6.0);
        }
        if let Some((id, allow)) = answer {
            self.mcp_answer(id, allow);
        }
    }

    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    fn mcp_auth_ui(&mut self, ctx: &egui::Context) {
        let Some(req) = self.mcp.auth_requests.front().cloned() else { return };
        let left = 120.0 - req.asked.elapsed().as_secs_f32();
        let mut decision = None;
        let max_w = (ctx.content_rect().width() - 24.0).clamp(260.0, 440.0);
        egui::Window::new("Authorize MCP Client")
            .id(egui::Id::new("mcp_oauth_confirm"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .movable(false)
            .default_width(max_w)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .inner_margin(egui::Margin::same(18))
                    .stroke(Stroke::new(1.0, theme::divider())),
            )
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("{} wants to connect via MCP (OAuth 2.1)", req.client_name)).size(14.5).strong().color(Color32::WHITE));
                if !req.client_id.is_empty() {
                    ui.add_space(2.0);
                    ui.label(RichText::new(format!("Client ID: {}", req.client_id)).size(11.5).color(theme::text_dim()));
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("This client will only be able to run the tool groups enabled under Permissions, and can be revoked at any time.")
                        .size(12.0)
                        .color(theme::text_dim()),
                );
                ui.add_space(6.0);
                ui.label(RichText::new(format!("Expires in {:.0} s", left.max(0.0))).size(11.0).color(theme::text_dim()));
                ui.add_space(12.0);
                let touch_sized = mcp_touch_sized(ctx.content_rect().width() < 640.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if primary_btn(ui, "Approve", 88.0, touch_sized).clicked() {
                        decision = Some(true);
                    }
                    ui.add_space(8.0);
                    if secondary_btn(ui, "Deny", 76.0, touch_sized).clicked() {
                        decision = Some(false);
                    }
                });
            });
        if let Some(approved) = decision {
            if let Some(done) = self.mcp.auth_requests.pop_front() {
                if let Some(w) = &self.mcp.web {
                    w.send_auth_decision(&done.auth_id, approved);
                }
            }
        }
    }

    /// The oldest call waiting for an OK, styled like Experience Settings' modals.
    fn mcp_confirm_ui(&mut self, ctx: &egui::Context) {
        let Some((job, act, at)) = self.mcp.confirm.front() else { return };
        let (tool, client, act) = (job.tool.clone(), job.client.clone(), *act);
        let mut args = serde_json::to_string_pretty(&job.args).unwrap_or_default();
        clip_text(&mut args, 4000);
        let left = 120.0 - at.elapsed().as_secs_f32();
        let live = self.live_team_create_ids().is_some();
        let mut answer = None;
        let max_w = (ctx.content_rect().width() - 24.0).clamp(260.0, 480.0);
        egui::Window::new("Allow MCP Tool Call?")
            .id(egui::Id::new("mcp_confirm"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(!rustudio_core::rustudio_settings::touch_device())
            .movable(!rustudio_core::rustudio_settings::touch_device())
            .default_width(max_w)
            .max_width(ctx.content_rect().width() - 16.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::panel())
                    .inner_margin(egui::Margin::same(18))
                    .stroke(Stroke::new(1.0, theme::divider())),
            )
            .show(ctx, |ui| {
                ui.label(RichText::new(format!("{client} wants to run {tool}")).size(14.5).strong().color(Color32::WHITE));
                if live {
                    ui.add_space(6.0);
                    warning_banner(ui, "This place is a live Team Create session: this change reaches every collaborator.");
                }
                ui.add_space(8.0);
                card_frame(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        ui.label(RichText::new(&args).monospace().size(11.5).color(theme::text()));
                    });
                });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("Auto-declines in {:.0} s · {} more waiting", left.max(0.0), self.mcp.confirm.len() - 1))
                        .size(11.0)
                        .color(theme::text_dim()),
                );
                ui.add_space(12.0);
                let touch_sized = mcp_touch_sized(ctx.content_rect().width() < 640.0);
                ui.horizontal_wrapped(|ui| {
                    if primary_btn(ui, "Allow", 78.0, touch_sized).clicked() {
                        answer = Some(1);
                    }
                    if secondary_btn(ui, "Deny", 72.0, touch_sized).clicked() {
                        answer = Some(0);
                    }
                    if secondary_btn(ui, "Allow All Session", 126.0, touch_sized).clicked() {
                        answer = Some(2);
                    }
                });
            });
        match answer {
            Some(2) => {
                self.mcp.allow_all = true;
                let ids: Vec<u64> = self.mcp.confirm.iter().map(|(_, id, _)| *id).collect();
                for id in ids {
                    self.mcp_answer(id, true);
                }
            }
            Some(a) => self.mcp_answer(act, a == 1),
            None => {}
        }
    }
}

// ------------------------------------------------------------------ Studio Layout Primitives (matching game_settings_ui)

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(14.5).strong().color(Color32::WHITE));
}

fn section_divider(ui: &mut egui::Ui) {
    let w = ui.available_width().max(1.0);
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, theme::divider());
}

fn setting_row(ui: &mut egui::Ui, narrow: bool, label: &str, body: impl FnOnce(&mut egui::Ui)) {
    if narrow {
        ui.label(RichText::new(label).size(13.0).strong().color(theme::text()));
        ui.add_space(4.0);
        body(ui);
        return;
    }
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(LABEL_COL_WIDTH, 22.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.set_min_width(LABEL_COL_WIDTH);
                ui.set_max_width(LABEL_COL_WIDTH);
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(label).size(13.0).color(theme::text())).wrap());
            },
        );
        ui.add_space(10.0);
        ui.vertical(|ui| {
            body(ui);
        });
    });
}

fn toggle_row(ui: &mut egui::Ui, value: &mut bool, tooltip: Option<&str>, touch_sized: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let mut r = studio_toggle(ui, value, touch_sized);
        changed = r.changed();
        ui.add_space(6.0);
        let mut lbl = ui.add(
            egui::Label::new(
                RichText::new(if *value { "On" } else { "Off" })
                    .size(12.5)
                    .strong()
                    .color(if *value { STUDIO_BLUE } else { theme::text_dim() }),
            )
            .sense(Sense::click()),
        );
        if lbl.clicked() {
            *value = !*value;
            changed = true;
        }
        if let Some(tip) = tooltip {
            r = r.on_hover_text(tip);
            lbl = lbl.on_hover_text(tip);
            let _ = (r, lbl);
        }
    });
    changed
}

/// Studio-style pill toggle switch (exact match of Experience Settings' `studio_toggle`).
fn studio_toggle(ui: &mut egui::Ui, on: &mut bool, touch_sized: bool) -> egui::Response {
    let desired = if touch_sized { Vec2::new(48.0, 36.0) } else { Vec2::new(36.0, 20.0) };
    let (hit_rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let pill_size = if touch_sized { Vec2::new(44.0, 26.0) } else { desired };
    let rect = Rect::from_center_size(hit_rect.center(), pill_size);
    let p = ui.painter();
    let radius = rect.height() * 0.5;
    let bg = if *on {
        if resp.hovered() { STUDIO_BLUE_HOVER } else { STUDIO_BLUE }
    } else if resp.hovered() {
        Color32::from_rgb(76, 80, 92)
    } else {
        Color32::from_rgb(60, 63, 74)
    };
    p.rect_filled(rect, radius, bg);
    let knob_x = if *on { rect.max.x - radius } else { rect.min.x + radius };
    p.circle_filled(Pos2::new(knob_x, rect.center().y), radius - 3.0, Color32::WHITE);
    resp
}

fn card_frame(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn mono_pill_box(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(theme::panel_dark())
        .stroke(Stroke::new(1.0, theme::divider()))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).monospace().size(12.0).color(theme::text())).wrap());
        });
}

fn snippet_card(ui: &mut egui::Ui, title: &str, text: &str, rows: usize, touch_sized: bool) {
    card_frame(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(13.0).strong().color(Color32::WHITE));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let lbl = if is_recently_copied(ui.ctx(), title) { "Copied!" } else { "Copy" };
                if secondary_small_btn(ui, lbl, touch_sized).clicked() {
                    copy_text(ui.ctx(), text.to_string());
                    mark_copied(ui.ctx(), title);
                }
            });
        });
        ui.add_space(6.0);
        if rustudio_core::rustudio_settings::touch_device() {
            egui::Frame::NONE
                .fill(theme::bg())
                .stroke(Stroke::new(1.0, theme::divider()))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(8, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::horizontal()
                        .id_salt(("mcp_snippet_hscroll", title))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(text).monospace().size(11.5).color(theme::text()),
                                )
                                .extend(),
                            );
                        });
                });
        } else {
            let mut t = text.to_string();
            ui.add(
                egui::TextEdit::multiline(&mut t)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(rows)
                    .desired_width(f32::INFINITY),
            );
        }
    });
}

fn warning_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(240, 180, 60, 26))
        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(240, 180, 60, 90)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.5).color(theme::warn())).wrap());
        });
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
fn info_banner(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(0, 162, 255, 22))
        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 162, 255, 70)))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(11.5).color(theme::text())).wrap());
        });
}

fn primary_btn(ui: &mut egui::Ui, label: &str, min_w: f32, touch_sized: bool) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 30.0 };
    ui.add(
        egui::Button::new(RichText::new(label).strong().size(13.0).color(Color32::WHITE))
            .fill(STUDIO_BLUE)
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(min_w, min_h)),
    )
}

fn secondary_btn(ui: &mut egui::Ui, label: &str, min_w: f32, touch_sized: bool) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 30.0 };
    ui.add(
        egui::Button::new(RichText::new(label).size(13.0).color(theme::text()))
            .fill(theme::panel_alt())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(min_w, min_h)),
    )
}

fn secondary_small_btn(ui: &mut egui::Ui, label: &str, touch_sized: bool) -> egui::Response {
    let min_h = if touch_sized { 36.0 } else { 24.0 };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(theme::text()))
            .fill(theme::panel_alt())
            .stroke(Stroke::new(1.0, theme::divider()))
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(0.0, min_h)),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn snippets_carry_the_url_and_token() {
        let s = super::snippets("http://127.0.0.1:44755/mcp", Some("abc"));
        assert!(s.claude_http.contains("--transport http rustudio http://127.0.0.1:44755/mcp --header \"Authorization: Bearer abc\""), "{}", s.claude_http);
        assert!(s.claude_stdio.ends_with(" mcp") && s.claude_stdio.contains("-- "));
        let j: serde_json::Value = serde_json::from_str(&s.json_http).unwrap();
        assert_eq!(j["mcpServers"]["rustudio"]["headers"]["Authorization"], "Bearer abc");
        let n = super::snippets("http://x/mcp", None);
        assert!(!n.claude_http.contains("--header"));
        assert_eq!(super::shell_quote("/a b/c"), "'/a b/c'");
    }

    #[test]
    fn mcp_panel_fits_and_clicks_copy_url_on_iphone_portrait_and_landscape() {
        for (w, h) in [(390.0_f32, 844.0_f32), (852.0_f32, 393.0_f32)] {
            let ctx = egui::Context::default();
            let mut app = crate::app::RustudioApp::new_in(&ctx, None, None, None, crate::app::Harness::test_empty(), false);
            let ed = &mut app.ed;
            ed.mcp.panel_open = true;
            ed.mcp.error = Some("A very long connection error message that must never push footer buttons off-screen".into());

            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(w, h));
            let mut raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            // Render two frames so egui settles layout.
            for _ in 0..2 {
                let mut o = ctx.run_ui(raw.clone(), |ui| {
                    ed.mcp_windows(ui.ctx());
                });
                o.textures_delta.clear();
            }
            let panel = ed.ui_rects.get("mcp.panel").copied().expect("mcp.panel rect");
            assert!(
                panel.min.x >= -0.5 && panel.min.y >= -0.5 && panel.max.x <= w + 0.5 && panel.max.y <= h + 0.5,
                "panel {panel:?} overflowed {w}x{h}"
            );

            // Click the "Copy URL" button in the right-aligned footer (left of "Done").
            let copy_pos = egui::Pos2::new(panel.max.x - 115.0, panel.max.y - 24.0);
            raw.events = vec![
                egui::Event::PointerMoved(copy_pos),
                egui::Event::PointerButton {
                    pos: copy_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
            ];
            let mut o = ctx.run_ui(raw.clone(), |ui| {
                ed.mcp_windows(ui.ctx());
            });
            o.textures_delta.clear();
            raw.events = vec![
                egui::Event::PointerMoved(copy_pos),
                egui::Event::PointerButton {
                    pos: copy_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ];
            let mut out = ctx.run_ui(raw, |ui| {
                ed.mcp_windows(ui.ctx());
            });
            out.textures_delta.clear();
            let copied = out.platform_output.commands.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_)));
            assert!(copied, "Copy URL tap at {copy_pos:?} in {panel:?} ({w}x{h}) did not trigger CopyText");
            assert!(super::is_recently_copied(&ctx, "footer_url"), "footer_url not marked copied on {w}x{h}");

            // Non-scrollable chrome rects must be published covering Copy URL / Done & top tabs.
            let no_scroll = ctx
                .data(|d| d.get_temp::<Vec<egui::Rect>>(egui::Id::new(super::MCP_NO_SCROLL_RECTS_KEY)))
                .expect("MCP_NO_SCROLL_RECTS_KEY must be published while panel is open");
            assert!(
                no_scroll.iter().any(|r| r.contains(copy_pos)),
                "footer Copy URL pos {copy_pos:?} must be covered by MCP_NO_SCROLL_RECTS_KEY ({no_scroll:?})"
            );

            // Closing the panel clears MCP_NO_SCROLL_RECTS_KEY.
            ed.mcp.panel_open = false;
            let mut close_out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    ed.mcp_windows(ui.ctx());
                },
            );
            close_out.textures_delta.clear();
            let cleared = ctx.data(|d| d.get_temp::<Vec<egui::Rect>>(egui::Id::new(super::MCP_NO_SCROLL_RECTS_KEY)));
            assert!(cleared.is_none(), "MCP_NO_SCROLL_RECTS_KEY must be cleared when MCP panel closes");
        }
    }
}
