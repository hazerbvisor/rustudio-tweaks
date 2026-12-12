//! Desktop ribbon density. Panel placement belongs to the normal editor dock.
use crate::studio_ui::RibbonTab;
use egui::{Context, RichText};
use rustudio_core::rustudio_settings as settings;
use rustudio_engine::theme;
use serde::{Deserialize, Serialize};

const PREFS: &str = "desktop_compact_layout";

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Density {
    #[default]
    Auto,
    Comfortable,
    Compact,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Orientation {
    collapsed: bool,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    density: Density,
    labels: Option<bool>,
    layouts: [Orientation; 2],
}

#[derive(Default)]
pub struct State {
    prefs: Preferences,
    loaded: bool,
    portrait: bool,
    pub compact: bool,
    pub dialog: bool,
}

impl State {
    pub fn update(&mut self, ctx: &Context) {
        if !self.loaded {
            self.prefs = settings::saved_value(PREFS)
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            self.loaded = true;
        }
        // Use device points, independent of the user's zoom and soft keyboard.
        let size = ctx.content_rect().size() * ctx.zoom_factor();
        self.portrait = size.y > size.x;
        self.compact = match self.prefs.density {
            Density::Auto => settings::touch_device() && size.min_elem() < 600.0,
            Density::Compact => true,
            Density::Comfortable => false,
        };
    }
    fn save(&self) {
        settings::set(PREFS, serde_json::to_value(self.prefs).ok());
        settings::flush();
    }
    fn layout(&self) -> Orientation {
        self.prefs.layouts[self.portrait as usize]
    }
    fn current(&mut self) -> &mut Orientation {
        &mut self.prefs.layouts[self.portrait as usize]
    }
    pub fn collapsed(&self) -> bool {
        self.layout().collapsed
    }
    pub fn icons_only(&self) -> bool {
        !self.prefs.labels.unwrap_or(!self.compact)
    }
    pub fn pick_tab(&mut self, old: RibbonTab, new: RibbonTab) {
        let collapsed = old == new && !self.collapsed();
        if collapsed != self.collapsed() {
            self.current().collapsed = collapsed;
            self.save();
        }
    }
    pub fn settings_ui(&mut self, ctx: &Context) {
        if !self.dialog {
            return;
        }
        let before = self.prefs;
        let mut open = true;
        egui::Window::new("Desktop Layout")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(320.0)
            .max_height((ctx.content_rect().height() - 70.0).max(120.0))
            .vscroll(true)
            .show(ctx, |ui| {
                ui.spacing_mut().interact_size.y = 28.0;
                ui.label(RichText::new("UI density").strong());
                ui.horizontal(|ui| {
                    for (choice, label) in [
                        (Density::Auto, "Auto"),
                        (Density::Comfortable, "Comfortable"),
                        (Density::Compact, "Compact"),
                    ] {
                        ui.selectable_value(&mut self.prefs.density, choice, label);
                    }
                });
                ui.label(
                    RichText::new("Auto uses Compact on small touch screens.")
                        .small()
                        .color(theme::text_dim()),
                );
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Tool labels");
                    ui.selectable_value(&mut self.prefs.labels, None, "Auto");
                    ui.selectable_value(&mut self.prefs.labels, Some(true), "On");
                    ui.selectable_value(&mut self.prefs.labels, Some(false), "Off");
                });
                ui.separator();
                let orientation = if self.portrait {
                    "portrait"
                } else {
                    "landscape"
                };
                ui.checkbox(
                    &mut self.current().collapsed,
                    format!("Collapse ribbon in {orientation}"),
                );
                ui.label(
                    RichText::new("Tap the active tab to toggle tools.")
                        .small()
                        .color(theme::text_dim()),
                );
                if ui.button("Reset toolbar preferences").clicked() {
                    self.prefs = Preferences::default();
                }
            });
        self.dialog = open;
        if self.prefs != before {
            self.save();
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_panel_preferences_do_not_affect_toolbar() {
        let prefs = serde_json::from_str(r#"{"overlay":true,"auto_hide":true,"layouts":[{"inspector":"Explorer","collapsed":true},{}]}"#).unwrap();
        let mut state = State {
            prefs,
            compact: true,
            ..Default::default()
        };
        assert!(state.collapsed() && state.icons_only());
        state.portrait = true;
        assert!(!state.collapsed());
        state.prefs.labels = Some(true);
        assert!(!state.icons_only());
    }
}
