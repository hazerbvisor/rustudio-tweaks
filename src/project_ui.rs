//! Project folder creation (`File > Save as Project Folder…`) and per-project
//! configuration (`File > Project Settings…`, `rustudio.toml`), unified inside
//! the File Sync dock panel.
//!
//! File menu entries (`export_project`, `project_settings`) hotlink straight
//! into the File Sync panel instead of spawning separate floating dialogs.

use std::path::PathBuf;

use egui::{Align, Color32, CornerRadius, Layout, Margin, Pos2, RichText, Sense, Stroke, Vec2};
#[cfg(any(target_os = "ios", target_os = "android"))]
use rustudio_core::ios_dialog as rfd;
use rustudio_engine::{theme, ti};

use crate::app::{Editor, Tab as DockTab};
use crate::file_sync::ui::{SettingsSubtab, Tab as FsTab};
use crate::project::FileKind;
use crate::project_config::{kind_label, LineEndings, LuaExt, ProjectConfig, SyncRule, KINDS};
use crate::project_export::{ExportOptions, CONTAINERS};

/// Save as Project Folder: where, and what goes to files.
pub struct ExportDialog {
    pub opts: ExportOptions,
    /// The folder the project folder is made in.
    pub parent: String,
    pub open_after: bool,
    /// Keep this place open and attach the new folder with File Sync
    /// (Place wins), instead of reopening it as a project.
    pub attach_after: bool,
    pub error: Option<String>,
}

/// Project Config: an editable copy of the active project's `rustudio.toml`.
pub struct SettingsDialog {
    /// Which project file this draft was loaded from (used to auto-refresh
    /// when the user switches projects).
    pub source_file: PathBuf,
    pub cfg: ProjectConfig,
    pub ignore_text: String,
    pub error: Option<String>,
    pub saved_flash: Option<std::time::Instant>,
}

fn safe_name(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_alphanumeric() || "-_ ".contains(c) { c } else { '_' })
        .collect();
    let s = s.trim().replace(' ', "-");
    if s.is_empty() { "game".into() } else { s }
}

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

fn pill_toggle(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = Vec2::new(34.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let p = ui.painter();
    let r = rect.height() * 0.5;
    let accent = theme::accent();
    let bg = if *on {
        if resp.hovered() { accent.gamma_multiply(1.1) } else { accent }
    } else if resp.hovered() {
        theme::hover_bg().gamma_multiply(1.3)
    } else {
        theme::divider().gamma_multiply(1.25)
    };
    p.rect_filled(rect, r, bg);
    let knob_x = if *on { rect.max.x - r } else { rect.min.x + r };
    p.circle_filled(Pos2::new(knob_x, rect.center().y), r - 2.5, Color32::WHITE);
    resp
}

fn toggle_setting(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: Option<&str>,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    let total_w = ui.available_width();
    let gap = 12.0;
    let text_w = (total_w - 36.0 - gap).max(60.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.set_min_width(text_w);
                ui.set_max_width(text_w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(title).size(12.5).color(theme::text())).wrap());
                if let Some(sub) = subtitle {
                    ui.add(
                        egui::Label::new(RichText::new(sub).size(11.0).color(theme::text_dim()))
                            .wrap(),
                    );
                }
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed = pill_toggle(ui, value).changed();
        });
    });
    changed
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

fn primary_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let accent = theme::accent();
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).strong().color(theme::text_on(accent)))
            .fill(accent)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 28.0)),
    )
}

fn error_banner(ui: &mut egui::Ui, text: &str) {
    let dark = theme::is_dark();
    let err = theme::error();
    egui::Frame::new()
        .fill(err.gamma_multiply(if dark { 0.16 } else { 0.10 }))
        .stroke(Stroke::new(1.0, err.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                ti::paint(ui.painter(), ir, "alert-triangle", err);
                ui.add(egui::Label::new(RichText::new(text).size(12.0).color(err)).wrap());
            });
        });
}

impl Editor {
    fn build_export_draft(&self, attach_after: bool) -> ExportDialog {
        let name = self
            .game
            .doc
            .cloud
            .as_ref()
            .map(|c| if c.experience.is_empty() { c.name.clone() } else { c.experience.clone() })
            .or_else(|| {
                self.game
                    .doc
                    .path
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "game".into());
        let parent = self
            .game
            .doc
            .path
            .as_ref()
            .and_then(|p| p.parent())
            .map(PathBuf::from)
            .unwrap_or_else(rustudio_core::paths::home);
        ExportDialog {
            opts: ExportOptions { name: safe_name(&name), ..Default::default() },
            parent: parent.display().to_string(),
            open_after: !attach_after,
            attach_after,
            error: None,
        }
    }

    /// `File > Save as Project Folder…`: hotlinks into the unified File Sync
    /// panel with the inline project export view open.
    pub fn open_export_dialog(&mut self) {
        self.project_export = Some(self.build_export_draft(false));
        self.file_sync.tab = FsTab::Sync;
        self.ui.panel_requests.push((DockTab::FileSync, Some(true)));
    }

    /// File Sync's "New / Export Project…": same inline view inside File Sync,
    /// defaulted to attaching the newly created folder with File Sync.
    pub fn open_export_dialog_attach(&mut self) {
        self.project_export = Some(self.build_export_draft(true));
        self.file_sync.tab = FsTab::Sync;
        self.ui.panel_requests.push((DockTab::FileSync, Some(true)));
    }

    /// `File > Project Settings…`: hotlinks straight into File Sync's
    /// Settings → Project Config sub-tab (works for both opened project
    /// folders and attached File Sync projects).
    pub fn open_settings_dialog(&mut self) {
        self.ensure_project_settings_loaded(true);
        self.file_sync.tab = FsTab::Settings;
        self.file_sync.settings_subtab = SettingsSubtab::Project;
        self.ui.panel_requests.push((DockTab::FileSync, Some(true)));
    }

    /// Returns the active project's `(project_file, config)` from either an
    /// opened project folder or an attached File Sync project.
    pub(crate) fn active_project_config(&self) -> Option<(PathBuf, ProjectConfig)> {
        if let Some(st) = self.project.as_ref() {
            Some((st.file.clone(), (*st.config).clone()))
        } else if let Some(att) = self.file_sync.att.as_ref() {
            Some((att.st.file.clone(), (*att.st.config).clone()))
        } else {
            None
        }
    }

    /// Ensures `self.project_settings` matches the currently active project.
    pub(crate) fn ensure_project_settings_loaded(&mut self, force_reload: bool) {
        let Some((file, cfg)) = self.active_project_config() else {
            self.project_settings = None;
            return;
        };
        let needs_load = force_reload
            || self
                .project_settings
                .as_ref()
                .is_none_or(|d| d.source_file != file);
        if needs_load {
            self.project_settings = Some(SettingsDialog {
                source_file: file,
                ignore_text: cfg.ignore_globs.join("\n"),
                cfg,
                error: None,
                saved_flash: None,
            });
        }
    }

    /// Inline "Save as Project Folder" view embedded directly inside the
    /// unified File Sync panel.
    pub(crate) fn file_sync_export_inline_ui(&mut self, ui: &mut egui::Ui) {
        let Some(mut d) = self.project_export.take() else { return };
        let mut keep = true;
        let mut go = false;
        let mut browse: Option<String> = None;

        let root = self.game.doc.dom.root_ref();
        let present: Vec<(&str, bool)> = CONTAINERS
            .iter()
            .copied()
            .filter(|(c, _)| {
                let mut r = root;
                c.split('/').all(|seg| {
                    let next = self.game.doc.dom.get_by_ref(r).and_then(|i| {
                        i.children()
                            .iter()
                            .copied()
                            .find(|k| self.game.doc.dom.get_by_ref(*k).is_some_and(|x| x.name == seg))
                    });
                    next.map(|n| r = n).is_some()
                })
            })
            .collect();

        let dark = theme::is_dark();
        let accent = theme::accent();

        // Top back-navigation bar
        ui.horizontal(|ui| {
            let back = ui.add(
                egui::Button::new(
                    RichText::new("← Back").size(12.0).color(theme::text_dim()),
                )
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::NONE)
                .min_size(Vec2::new(0.0, 22.0)),
            );
            if back.clicked() {
                keep = false;
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new("Save as Project Folder")
                    .size(13.0)
                    .strong()
                    .color(theme::text()),
            );
        });
        ui.add_space(8.0);

        // Hero card
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (badge, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
                ui.painter().rect_filled(
                    badge,
                    CornerRadius::same(7),
                    accent.gamma_multiply(if dark { 0.18 } else { 0.12 }),
                );
                ti::paint(ui.painter(), badge.shrink(7.0), "folder-plus", accent);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        RichText::new("Export Rojo / Argon Project")
                            .size(13.0)
                            .strong()
                            .color(theme::text()),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Writes scripts as source files; everything else stays in a place file beside the project.",
                            )
                            .size(11.5)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                });
            });
        });

        ui.add_space(8.0);

        // Name & Location card
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.label(RichText::new("Project Name").size(11.5).strong().color(theme::text_dim()));
            ui.add(
                egui::TextEdit::singleline(&mut d.opts.name)
                    .desired_width(f32::INFINITY)
                    .hint_text("my-experience"),
            );

            ui.add_space(2.0);
            ui.label(RichText::new("Location").size(11.5).strong().color(theme::text_dim()));
            ui.horizontal(|ui| {
                let browse_w = 74.0;
                let field_w = (ui.available_width() - browse_w - 6.0).max(80.0);
                ui.add(
                    egui::TextEdit::singleline(&mut d.parent).desired_width(field_w),
                );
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
                    browse = Some(d.parent.clone());
                }
            });

            ui.add_space(2.0);
            let out_path = PathBuf::from(&d.parent)
                .join(safe_name(&d.opts.name))
                .display()
                .to_string();
            egui::Frame::new()
                .fill(theme::bg().gamma_multiply(if dark { 0.85 } else { 1.0 }))
                .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(5))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (ir, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                        ti::paint(ui.painter(), ir, "folder", theme::select());
                        ui.add(
                            egui::Label::new(
                                RichText::new(&out_path)
                                    .monospace()
                                    .size(11.0)
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&out_path);
                    });
                });
        });

        ui.add_space(8.0);

        // Synced Services card
        let selected_count = present
            .iter()
            .filter(|(c, _)| d.opts.containers.iter().any(|x| x == c))
            .count();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Synced Services")
                        .size(12.5)
                        .strong()
                        .color(theme::text()),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{selected_count}/{}", present.len()))
                            .size(11.0)
                            .color(theme::text_dim()),
                    );
                });
            });
            ui.add_space(6.0);
            if present.is_empty() {
                ui.label(
                    RichText::new("No standard services present in this place.")
                        .size(12.0)
                        .color(theme::text_dim()),
                );
            } else if ui.available_width() >= 290.0 {
                ui.columns(2, |cols| {
                    for col in cols.iter_mut() {
                        col.spacing_mut().item_spacing.y = 5.0;
                    }
                    let half = present.len().div_ceil(2);
                    for (n, (c, _)) in present.iter().enumerate() {
                        let col_idx = if n < half { 0 } else { 1 };
                        let mut on = d.opts.containers.iter().any(|x| x == c);
                        if cols[col_idx]
                            .checkbox(&mut on, RichText::new(*c).size(12.0).color(theme::text()))
                            .changed()
                        {
                            d.opts.containers.retain(|x| x != c);
                            if on {
                                d.opts.containers.push(c.to_string());
                            }
                        }
                    }
                });
            } else {
                ui.spacing_mut().item_spacing.y = 4.0;
                for (c, _) in &present {
                    let mut on = d.opts.containers.iter().any(|x| x == c);
                    if ui
                        .checkbox(&mut on, RichText::new(*c).size(12.0).color(theme::text()))
                        .changed()
                    {
                        d.opts.containers.retain(|x| x != c);
                        if on {
                            d.opts.containers.push(c.to_string());
                        }
                    }
                }
            }
        });

        ui.add_space(8.0);

        // Options card
        card(ui, |ui| {
            ui.label(RichText::new("Options").size(12.5).strong().color(theme::text()));
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            toggle_setting(
                ui,
                "Use .lua extensions",
                Some("Write .lua instead of .luau"),
                &mut d.opts.lua,
            );
            toggle_setting(
                ui,
                "Keep sourcemap.json updated",
                Some("For luau-lsp autocompletion and types"),
                &mut d.opts.sourcemap,
            );
            if toggle_setting(
                ui,
                "Attach with File Sync",
                Some("Keep this place open and link the new folder"),
                &mut d.attach_after,
            ) && d.attach_after
            {
                d.open_after = false;
            }
            if toggle_setting(
                ui,
                "Open project folder afterwards",
                Some("Switch to editing the folder directly"),
                &mut d.open_after,
            ) && d.open_after
            {
                d.attach_after = false;
            }
        });

        if let Some(e) = &d.error {
            ui.add_space(8.0);
            error_banner(ui, e);
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary_btn(ui, "Save Project Folder").clicked() {
                    go = true;
                }
                ui.add_space(4.0);
                if secondary_btn(ui, "Cancel").clicked() {
                    keep = false;
                }
            });
        });

        if let Some(start) = browse {
            use crate::file_dialog::{Kind, Purpose};
            let fd = rfd::AsyncFileDialog::new().set_directory(&start);
            self.dialogs.start(Purpose::ProjectParent, fd, Kind::PickFolder);
        }
        if go {
            let dir = PathBuf::from(&d.parent).join(safe_name(&d.opts.name));
            let mut opts = d.opts.clone();
            opts.name = safe_name(&opts.name);
            if let Some(c) = &self.game.doc.cloud {
                opts.place_id = Some(c.place_id);
                opts.game_id = Some(c.universe_id);
            }
            self.game.sync_camera_to_doc();
            match crate::project_export::export(&self.game.doc, &dir, &opts) {
                Ok(rep) => {
                    self.info(format!(
                        "Saved as project folder {}: {} scripts, {} folders, {} model files",
                        dir.display(),
                        rep.scripts,
                        rep.folders,
                        rep.models
                    ));
                    for w in rep.warnings.iter().take(20) {
                        self.warn(format!("Project export: {w}"));
                    }
                    if d.attach_after {
                        if let Err(e) = self.file_sync_attach(
                            &rep.project_file,
                            crate::file_sync::settings::Initial::Place,
                        ) {
                            self.error(format!(
                                "Saved the project, but File Sync couldn't attach it: {e}"
                            ));
                        }
                    } else if d.open_after {
                        self.open_project(&rep.project_file);
                    }
                    return;
                }
                Err(e) => d.error = Some(e),
            }
        }
        if keep {
            self.project_export = Some(d);
        }
    }

    /// Inline "Project Config" (`rustudio.toml`) view embedded inside
    /// File Sync's `Settings` tab. Works for both opened project folders and
    /// File Sync-attached projects.
    pub(crate) fn file_sync_project_config_inline_ui(&mut self, ui: &mut egui::Ui) {
        self.ensure_project_settings_loaded(false);
        let Some(mut d) = self.project_settings.take() else {
            card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                    ti::paint(ui.painter(), ir, "folder-code", theme::text_dim());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("No active project")
                            .size(13.0)
                            .strong()
                            .color(theme::text()),
                    );
                    ui.add_space(2.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Attach a project folder or open one from File > Open Folder to edit its rustudio.toml config.",
                            )
                            .size(12.0)
                            .color(theme::text_dim()),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                });
            });
            return;
        };

        let mut save = false;
        let mut reset = false;
        let mut write_map = false;
        let dark = theme::is_dark();

        // Project path pill
        let root_str = d.cfg.root.display().to_string();
        egui::Frame::new()
            .fill(theme::bg().gamma_multiply(if dark { 0.85 } else { 1.0 }))
            .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.7)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(9, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    ti::paint(ui.painter(), ir, "folder", theme::select());
                    ui.add(
                        egui::Label::new(
                            RichText::new(&root_str)
                                .monospace()
                                .size(11.5)
                                .color(theme::text_dim()),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&root_str);
                });
            });

        ui.add_space(8.0);

        let c = &mut d.cfg;

        // Files card
        card(ui, |ui| {
            ui.label(RichText::new("Files").size(12.5).strong().color(theme::text()));
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 8.0;

            ui.horizontal(|ui| {
                ui.label(RichText::new("New scripts").size(12.5).color(theme::text()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("ps_lua")
                        .width(136.0)
                        .selected_text(match c.lua_ext {
                            LuaExt::Auto => "Match folder",
                            LuaExt::Luau => ".luau",
                            LuaExt::Lua => ".lua",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.lua_ext, LuaExt::Auto, "Match folder");
                            ui.selectable_value(&mut c.lua_ext, LuaExt::Luau, ".luau");
                            ui.selectable_value(&mut c.lua_ext, LuaExt::Lua, ".lua");
                        });
                });
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Line endings").size(12.5).color(theme::text()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("ps_le")
                        .width(136.0)
                        .selected_text(match c.line_endings {
                            LineEndings::Keep => "Keep file's",
                            LineEndings::Lf => "LF",
                            LineEndings::Crlf => "CRLF",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.line_endings, LineEndings::Keep, "Keep file's");
                            ui.selectable_value(&mut c.line_endings, LineEndings::Lf, "LF");
                            ui.selectable_value(&mut c.line_endings, LineEndings::Crlf, "CRLF");
                        });
                });
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new("Deleted instances").size(12.5).color(theme::text()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("ps_trash")
                        .width(136.0)
                        .selected_text(if c.trash { "Move to trash" } else { "Delete permanently" })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut c.trash, true, "Move to trash");
                            ui.selectable_value(&mut c.trash, false, "Delete permanently");
                        });
                });
            });

            toggle_setting(
                ui,
                "Legacy scripts",
                Some(".client files become LocalScripts instead of RunContext"),
                &mut c.emit_legacy_scripts,
            );
        });

        ui.add_space(8.0);

        // Sourcemap card
        card(ui, |ui| {
            ui.label(RichText::new("Sourcemap").size(12.5).strong().color(theme::text()));
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.y = 8.0;
            toggle_setting(
                ui,
                "Auto-update sourcemap",
                Some("Keeps luau-lsp types and requires in sync"),
                &mut c.sourcemap,
            );
            ui.horizontal(|ui| {
                let btn_w = 78.0;
                let field_w = (ui.available_width() - btn_w - 6.0).max(80.0);
                ui.add(
                    egui::TextEdit::singleline(&mut c.sourcemap_path)
                        .desired_width(field_w)
                        .hint_text("sourcemap.json"),
                );
                if ui
                    .add(
                        egui::Button::new(RichText::new("Write now").size(11.5).color(theme::text()))
                            .fill(if dark { theme::panel_alt() } else { theme::panel() })
                            .stroke(Stroke::new(1.0, theme::divider()))
                            .corner_radius(CornerRadius::same(5))
                            .min_size(Vec2::new(btn_w, 24.0)),
                    )
                    .clicked()
                {
                    write_map = true;
                }
            });
            toggle_setting(
                ui,
                "Include non-scripts",
                Some("Include Parts, Folders, and non-script instances"),
                &mut c.sourcemap_non_scripts,
            );
        });

        ui.add_space(8.0);

        // Ignored files card
        card(ui, |ui| {
            ui.label(RichText::new("Ignored Files").size(12.5).strong().color(theme::text()));
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new("Glob patterns, one per line, relative to the project folder.")
                        .size(11.0)
                        .color(theme::text_dim()),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::multiline(&mut d.ignore_text)
                    .font(egui::TextStyle::Monospace)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .hint_text("**/*.spec.luau"),
            );
        });

        ui.add_space(8.0);

        // Sync rules card (responsive card-per-rule layout — works cleanly in narrow panels!)
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Sync Rules").size(12.5).strong().color(theme::text()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_btn(ui, "+ Add rule").clicked() {
                        c.rules.push(SyncRule {
                            pattern: String::new(),
                            kind: Some(FileKind::Module),
                            child_pattern: None,
                            exclude: Vec::new(),
                            suffix: None,
                        });
                    }
                });
            });
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new("Matched top-to-bottom before default Rojo/Argon rules.")
                        .size(11.0)
                        .color(theme::text_dim()),
                )
                .wrap(),
            );
            if !c.rules.is_empty() {
                ui.add_space(6.0);
                let mut remove = None;
                let mut swap = None;
                let n = c.rules.len();
                for (i, r) in c.rules.iter_mut().enumerate() {
                    if i > 0 {
                        ui.add_space(6.0);
                    }
                    egui::Frame::new()
                        .fill(theme::panel())
                        .stroke(Stroke::new(1.0, theme::divider().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(8, 7))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 5.0;
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("#{}", i + 1))
                                        .size(11.0)
                                        .strong()
                                        .color(theme::text_dim()),
                                );
                                egui::ComboBox::from_id_salt(("ps_kind", i))
                                    .width(120.0)
                                    .selected_text(kind_label(r.kind))
                                    .show_ui(ui, |ui| {
                                        for (_, label, k) in KINDS {
                                            ui.selectable_value(&mut r.kind, *k, *label);
                                        }
                                    });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(ti::text("x", 12.0))
                                                .frame(false),
                                        )
                                        .on_hover_text("Remove rule")
                                        .clicked()
                                    {
                                        remove = Some(i);
                                    }
                                    if ui
                                        .add_enabled(
                                            i + 1 < n,
                                            egui::Button::new("↓").small().frame(false),
                                        )
                                        .clicked()
                                    {
                                        swap = Some((i, i + 1));
                                    }
                                    if ui
                                        .add_enabled(
                                            i > 0,
                                            egui::Button::new("↑").small().frame(false),
                                        )
                                        .clicked()
                                    {
                                        swap = Some((i, i - 1));
                                    }
                                });
                            });
                            ui.add(
                                egui::TextEdit::singleline(&mut r.pattern)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("Pattern (e.g. *.server.lua)"),
                            );
                            ui.columns(2, |cols| {
                                let mut suffix = r.suffix.clone().unwrap_or_default();
                                if cols[0]
                                    .add(
                                        egui::TextEdit::singleline(&mut suffix)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("Suffix (auto)"),
                                    )
                                    .changed()
                                {
                                    r.suffix = (!suffix.is_empty()).then_some(suffix);
                                }
                                let mut child = r.child_pattern.clone().unwrap_or_default();
                                if cols[1]
                                    .add(
                                        egui::TextEdit::singleline(&mut child)
                                            .desired_width(f32::INFINITY)
                                            .hint_text("Init file"),
                                    )
                                    .changed()
                                {
                                    r.child_pattern = (!child.is_empty()).then_some(child);
                                }
                            });
                            let mut ex = r.exclude.join(", ");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut ex)
                                        .desired_width(f32::INFINITY)
                                        .hint_text("Exclude globs (comma-separated)"),
                                )
                                .changed()
                            {
                                r.exclude = ex
                                    .split(',')
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                            }
                        });
                }
                if let Some((a, b)) = swap {
                    c.rules.swap(a, b);
                }
                if let Some(i) = remove {
                    c.rules.remove(i);
                }
            }
        });

        if let Some(e) = &d.error {
            ui.add_space(8.0);
            error_banner(ui, e);
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let just_saved = d
                .saved_flash
                .is_some_and(|t| t.elapsed().as_secs_f32() < 3.0);
            if just_saved {
                ui.label(
                    RichText::new("Saved!")
                        .size(12.0)
                        .strong()
                        .color(Color32::from_rgb(72, 199, 116)),
                );
            } else {
                ui.add(
                    egui::Label::new(
                        RichText::new("Writes rustudio.toml")
                            .size(11.0)
                            .color(theme::text_dim()),
                    )
                    .truncate(),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if primary_btn(ui, "Save & Reload").clicked() {
                    save = true;
                }
                ui.add_space(4.0);
                if secondary_btn(ui, "Reset").clicked() {
                    reset = true;
                }
            });
        });

        if write_map {
            let doc = &self.game.doc;
            let st_opt = self
                .project
                .as_mut()
                .or_else(|| self.file_sync.att.as_mut().map(|a| &mut a.st));
            if let Some(st) = st_opt {
                let mut tmp = (*st.config).clone();
                tmp.sourcemap = true;
                tmp.sourcemap_path = d.cfg.sourcemap_path.clone();
                tmp.sourcemap_non_scripts = d.cfg.sourcemap_non_scripts;
                let keep = std::mem::replace(&mut st.config, std::sync::Arc::new(tmp));
                st.update_sourcemap(doc);
                st.config = keep;
                let p = st.root.join(&d.cfg.sourcemap_path);
                self.info(format!("Project: wrote {}", p.display()));
            }
        }

        if reset {
            self.project_settings = None;
            self.ensure_project_settings_loaded(true);
            return;
        }

        if save {
            d.cfg.ignore_globs = d
                .ignore_text
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            d.cfg.rules.retain(|r| !r.pattern.trim().is_empty());
            let bad: Vec<String> = d
                .cfg
                .ignore_globs
                .iter()
                .chain(d.cfg.rules.iter().map(|r| &r.pattern))
                .filter(|g| glob::Pattern::new(g).is_err())
                .cloned()
                .collect();
            if !bad.is_empty() {
                d.error = Some(format!("Not a valid glob pattern: {}", bad.join(", ")));
            } else if let Some(file) = self.project.as_ref().map(|p| p.file.clone()) {
                if self.project.as_ref().is_some_and(|p| p.place_dirty) {
                    self.save_project();
                }
                match d.cfg.save(&file) {
                    Ok(()) => {
                        self.open_project(&file);
                        self.info("Project settings saved");
                        d.error = None;
                        d.saved_flash = Some(std::time::Instant::now());
                    }
                    Err(e) => d.error = Some(e),
                }
            } else if let Some(file) = self.file_sync.att.as_ref().map(|a| a.st.file.clone()) {
                match d.cfg.save(&file) {
                    Ok(()) => {
                        let _ = self.file_sync_attach(
                            &file,
                            crate::file_sync::settings::Initial::Place,
                        );
                        self.info("Project settings saved");
                        d.error = None;
                        d.saved_flash = Some(std::time::Instant::now());
                    }
                    Err(e) => d.error = Some(e),
                }
            }
        }

        self.project_settings = Some(d);
    }
}
